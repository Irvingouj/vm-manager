//! The pages under `/admin`, for Platform administrators
//! (blackbox/CONTRACT.md, "The Dashboard for Platform administrators"). The
//! person is a Platform administrator here: everyone else is refused before
//! [`Installed::admin`] is called, whatever the path, the method and the body.
//!
//! Each page is one reading of the API's own code (crate::api), so it shows
//! what the API answers from the same reading, within the same bounds:
//! every Application and the Operation log count against the readings at
//! once of Platform administrators, the API's and these pages' together.
//! Both surfaces use the registry's `switch` command with the gate's
//! approval to disable or enable an Application.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Response, StatusCode};

use super::Installed;
use super::admin_pages::GrantNotice;
use super::admin_pages::{self, LogShown, Section, Typed};
use super::pages::Records;
use super::pages::{self, Notice, Refusal, Viewer};
use super::path::{DashboardPath, DashboardPattern};
use crate::administrators::Change;
use crate::api::ApiError;
pub(crate) use crate::api::LogParams;
use crate::api::{
    AdminRead, AdminResourcePage, AdminResourcesView, LogFilter, LogProblem, LogQuery,
    MAX_ADMIN_PAGE, Which,
};
use crate::calendar::Timestamp;
use crate::page_input::{
    FormError, FormProblem as Unread, PageForm, fields_of, read_pairs_leaving_repeats,
};
use crate::registry::{ApplicationName, Switch, SwitchChange};
use crate::resource_access::ReadProblem;
use crate::resource_name::{Group, ResourceName};
use crate::resources::GrantWritten;
use crate::user::UserId;
use crate::who::{Address, Asked, EntryIn, EntryKind, EntryProblem, Named, Resolved, Takes};

type Answer = Response<Full<Bytes>>;

/// Whether `path` is one of the pages of Platform administrators: `/admin`
/// or under `/admin/`.
pub(super) fn is_admin_path(path: &str) -> bool {
    let admin = DashboardPattern::Admin.word();
    path == admin
        || path
            .strip_prefix(admin)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The query of the pages that take an `after`: the name the page of a list
/// goes on from.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct AfterParams {
    after: Option<String>,
}

/// The query of an administrators' page of a Resource: the notice a change
/// leads to, and the holder it was about (exactly one of the four).
#[derive(Debug, serde::Deserialize)]
pub(crate) struct ResourceParams {
    changed: Option<String>,
    #[serde(flatten)]
    holder: RevokeParams,
}

/// The query of the page that confirms a revoke, and the form of the
/// revoke: exactly one holder, as the Dashboard's addresses name it
/// (`group=`, `platform-group=`, `user=`, `email=` or `everyone=true`),
/// read through the API's reader of the revoke's query
/// (`api::HolderQuery`): a Group of the platform is its `group` with
/// `source=platform`. Written by [`holder_query`], read here: one type.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub(crate) struct RevokeParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(rename = "platform-group", skip_serializing_if = "Option::is_none")]
    platform_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    everyone: Option<String>,
}

impl RevokeParams {
    /// Who it names, by the API's reader of the same query.
    pub(crate) fn holder(self) -> Result<Asked, crate::api::HolderProblem> {
        let (group, source) = match (self.group, self.platform_group) {
            (Some(_), Some(_)) => {
                return Err(crate::api::HolderProblem(
                    "an entry names more than one thing: give one of user, group, email, everyone",
                ));
            }
            (None, Some(name)) => (
                Some(name),
                Some(crate::who::Source::Platform.word().to_owned()),
            ),
            (group, None) => (group, None),
        };
        crate::api::HolderQuery {
            group,
            user: self.user,
            email: self.email,
            everyone: self.everyone,
            source,
        }
        .holder()
    }
}

// The filters of the Operation log's page are the API's own struct
// ([`LogParams`], one for both readings of the log).

/// The fields of the form that sets a Grant, as the body holds them: each
/// given twice is left out (and named), the others keep their value.
#[derive(serde::Deserialize)]
struct GrantFields {
    kind: Option<String>,
    who: Option<String>,
    access: Option<String>,
    confirm: Option<String>,
}

/// What the form that sets a Grant gave, read: the fields, and those given
/// twice.
struct GrantRead {
    fields: GrantFields,
    twice: Vec<&'static str>,
}

fn grant_form(bytes: &[u8]) -> Result<GrantRead, Unread> {
    let text = std::str::from_utf8(bytes).map_err(|_| FormError::BrokenEscape)?;
    let read = read_pairs_leaving_repeats::<GrantFields>(text)?;
    Ok(GrantRead {
        fields: read.read,
        twice: read.left,
    })
}

/// The holder of a Grant as the Dashboard's addresses name it: one member
/// of the query (`group=`, `platform-group=`, `user=`, `email=` or
/// `everyone=true`), written by the one writer of a query from the type
/// the revoke reads.
pub(super) fn holder_query(named: &Named) -> String {
    // Copied once into the query's text (a link or a redirect).
    let value = Some(named.stored_name().to_owned());
    let query = match named.stored_kind() {
        EntryKind::Group => RevokeParams {
            group: value,
            ..RevokeParams::default()
        },
        EntryKind::PlatformGroup => RevokeParams {
            platform_group: value,
            ..RevokeParams::default()
        },
        EntryKind::User => RevokeParams {
            user: value,
            ..RevokeParams::default()
        },
        EntryKind::Email => RevokeParams {
            email: value,
            ..RevokeParams::default()
        },
        EntryKind::Everyone => RevokeParams {
            everyone: Some("true".to_owned()),
            ..RevokeParams::default()
        },
    };
    crate::query::write(&query).unwrap_or_default()
}

/// What the form's `who` names for `kind`, read by the one reader of an
/// entry; the words beside the field when it is not taken.
fn asked_of(kind: EntryKind, who: Option<String>) -> Result<Asked, WhoWords> {
    let entry = match kind {
        EntryKind::Everyone => match who.as_deref() {
            None | Some("") => EntryIn {
                everyone: Some(true),
                ..EntryIn::default()
            },
            Some(_) => return Err(WhoWords("Leave it empty to give everyone access.")),
        },
        _ if who.is_none() => {
            return Err(WhoWords(match kind {
                EntryKind::Group => {
                    "Give the Group, written exactly as the company's directory names it."
                }
                EntryKind::PlatformGroup => {
                    "Give the name of the Group of the platform, written exactly as it was made."
                }
                EntryKind::User => {
                    "Give the person's user id (they see it when they sign in to the Dashboard)."
                }
                _ => "Give the person's email address.",
            }));
        }
        EntryKind::Group => EntryIn {
            group: who,
            ..EntryIn::default()
        },
        EntryKind::PlatformGroup => EntryIn {
            group: who,
            source: Some(crate::who::Source::Platform),
            ..EntryIn::default()
        },
        EntryKind::User => EntryIn {
            user: who,
            ..EntryIn::default()
        },
        EntryKind::Email => EntryIn {
            email: who,
            ..EntryIn::default()
        },
    };
    entry.read(Takes::PeopleAndEveryone).map_err(|problem| WhoWords(match (kind, problem) {
        (_, EntryProblem::NotAnAddress) => {
            "An email address has exactly one @, with something on each side of it."
        }
        (EntryKind::Group, _) => {
            "A Group is 1 to 256 bytes of UTF-8 without a control character: write it exactly as the company's directory names it."
        }
        (EntryKind::PlatformGroup, _) => {
            "A Group's name is 1 to 256 bytes of UTF-8 without a control character."
        }
        (EntryKind::Email, _) => {
            "An email address is 1 to 256 bytes without a control character."
        }
        _ => "A user id is 1 to 256 bytes of UTF-8 without a control character.",
    }))
}

/// The words beside the form's `who` when it is not taken.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct WhoWords(&'static str);

impl Installed {
    /// `GET /admin/applications`: one page of `GET /v1/admin/applications`,
    /// from the same reading. Only `after` is read; other parameters are
    /// ignored.
    pub(super) async fn every_application_page(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> Answer {
        let after = match query {
            Ok(found) => found.after,
            Err(_) => return admin_pages::not_a_place(viewer),
        };
        if let Some(after) = &after
            && ApplicationName::check_shaped(after).is_err()
        {
            return admin_pages::not_a_place(viewer);
        }
        let read = match self
            .api()
            .read_every_application(Which::After(after.as_deref()), MAX_ADMIN_PAGE)
            .await
        {
            Ok(read) => read,
            Err(AdminRead::Busy) => {
                return admin_pages::busy(viewer, Section::Applications, "Every Application");
            }
            Err(AdminRead::TooLong(error) | AdminRead::Failed(error)) => {
                return self.unavailable(viewer, &error);
            }
        };
        admin_pages::every_application(
            viewer,
            &read.rows,
            &read.declared,
            after.as_deref(),
            read.next(),
        )
    }

    /// `GET /admin/applications/<name>/disable`: the page that confirms
    /// it, with its usage from a reading of every Application.
    pub(super) async fn confirm_disable(&self, viewer: &Viewer<'_>, name: &str) -> Answer {
        let Ok(typed) = ApplicationName::new(name) else {
            return admin_pages::no_application(viewer, name);
        };
        match self
            .api()
            .read_every_application(Which::Named(&typed), 1)
            .await
        {
            Ok(read) => match read.rows.first() {
                Some(application) => admin_pages::confirm_disable(viewer, application),
                None => admin_pages::no_application(viewer, name),
            },
            Err(AdminRead::Busy) => admin_pages::busy_card(viewer),
            Err(AdminRead::TooLong(error) | AdminRead::Failed(error)) => {
                self.unavailable(viewer, &error)
            }
        }
    }

    /// `POST /admin/applications/<name>/disable` (`disable`) and
    /// `/enable` share the registry command with the API. Redirect to the
    /// Application's page when made. Nothing in the body is looked at.
    pub(super) async fn switch(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        switch: Switch,
        body: PageForm,
    ) -> Answer {
        match body.bytes().await {
            Ok(_) => {}
            Err(Unread::TooLarge) => {
                return pages::refused(
                    viewer,
                    name,
                    &Refusal::Malformed("The form is larger than 4 KiB.".to_owned()),
                );
            }
            Err(Unread::TimedOut) => {
                return pages::refused(viewer, name, &Refusal::TimedOut);
            }
            Err(_) => {
                return pages::refused(
                    viewer,
                    name,
                    &Refusal::Malformed("The form could not be read: send it again.".to_owned()),
                );
            }
        }
        let Ok(typed) = ApplicationName::new(name) else {
            return admin_pages::no_application(viewer, name);
        };
        let Some(administrator) = viewer.admin else {
            return admin_pages::not_an_administrator(viewer);
        };
        match self
            .ingress()
            .registry()
            .switch(administrator, &typed, switch)
            .await
        {
            Ok(Some(switched)) => {
                let notice = match (switched.change, switch) {
                    (SwitchChange::AlreadyThere, _) => Notice::Nothing,
                    (SwitchChange::Made, Switch::Disable) => Notice::Disabled,
                    (SwitchChange::Made, Switch::Enable) => Notice::Enabled,
                };
                pages::see_other(&format!(
                    "{}?changed={}",
                    DashboardPath::Application(name),
                    notice.word()
                ))
            }
            Ok(None) => admin_pages::no_application(viewer, name),
            Err(error) => {
                crate::log::report(&crate::platform_db::PlatformDatabaseFailed {
                    error: error.to_string(),
                });
                pages::refused(viewer, name, &Refusal::Unavailable)
            }
        }
    }

    /// `GET /admin/operation-log`: the entries `GET /v1/operation-log`
    /// answers to the same filters with `limit=100`, from the same reading.
    pub(super) async fn operation_log_page(
        &self,
        viewer: &Viewer<'_>,
        query: Result<LogParams, FormError>,
        raw: &str,
    ) -> Answer {
        // What was typed is shown again beside the problem. A filter given
        // twice is named, and the others keep what they were typed; any
        // other query that is not read (a broken escape) shows nothing and
        // is told as the API's own check tells a `before` that is no place
        // in the log: an empty one is not.
        let (typed, asked) = match query {
            Ok(params) => (typed(&params), asked(params)),
            Err(FormError::Twice(name)) => match read_pairs_leaving_repeats::<LogParams>(raw) {
                Ok(found) => (typed(&found.read), Err(LogProblem::Repeated(name))),
                Err(_) => (Typed::default(), Err(LogProblem::Repeated(name))),
            },
            Err(_) => (
                Typed::default(),
                LogQuery::of_filters(std::collections::BTreeMap::from([(
                    LogFilter::Before,
                    String::new(),
                )])),
            ),
        };
        // Each Resource's mark: a Storage Resource is never shown as a
        // database.
        let kinds = self.api().resource_kinds();
        let asked = match asked {
            Ok(asked) => asked,
            Err(problem) => {
                let (field, words) = field_error(&problem, &typed);
                return admin_pages::operation_log(
                    viewer,
                    &typed,
                    &LogShown::Malformed { field, words },
                    &kinds,
                );
            }
        };
        match self.api().read_operation_log(&asked).await {
            Ok(read) => admin_pages::operation_log(
                viewer,
                &typed,
                &LogShown::Entries {
                    asked: &asked,
                    entries: &read.entries,
                    earlier: read.earlier,
                },
                &kinds,
            ),
            Err(AdminRead::Busy) => {
                admin_pages::operation_log(viewer, &typed, &LogShown::Busy, &kinds)
            }
            Err(AdminRead::TooLong(_)) => {
                admin_pages::operation_log(viewer, &typed, &LogShown::TooLong, &kinds)
            }
            Err(AdminRead::Failed(error)) => self.unavailable(viewer, &error),
        }
    }

    /// `GET /admin/resources`: one page of `GET /v1/admin/resources`, from
    /// the same reading, once the platform database is seen to answer.
    pub(super) async fn resources_page(
        &self,
        viewer: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> Answer {
        let after = match query {
            Ok(found) => found.after,
            Err(_) => return admin_pages::resources_not_a_place(viewer),
        };
        if let Some(after) = &after
            && crate::resources::ResourceName::check(after).is_err()
        {
            return admin_pages::resources_not_a_place(viewer);
        }
        if let Err(error) = self.ingress().registry().probe().await {
            return self.unavailable(viewer, &error);
        }
        let listing = self.resources().listing(after.as_deref());
        match AdminResourcesView::page(listing, usize::from(MAX_ADMIN_PAGE)).await {
            Ok(read) => admin_pages::resources(viewer, &read, after.as_deref()),
            Err(ReadProblem::Unknown(resource)) => admin_pages::grants_unknown(viewer, &resource),
            Err(ReadProblem::Database(error)) => self.unavailable(viewer, &error),
            Err(ReadProblem::Missing) => admin_pages::resources_not_a_place(viewer),
        }
    }

    fn resource_problem(&self, viewer: &Viewer<'_>, name: &str, problem: ReadProblem) -> Answer {
        match problem {
            ReadProblem::Missing => admin_pages::no_resource(viewer, name),
            ReadProblem::Unknown(resource) => admin_pages::grants_unknown(viewer, &resource),
            ReadProblem::Database(error) => self.unavailable(viewer, &error),
        }
    }

    /// `GET /admin/resources/<name>`: the Resource as `GET
    /// /v1/admin/resources/<name>` answers it and its Grants as `GET
    /// /v1/resources/<name>/grants` does, with the notice a change left.
    pub(super) async fn resource_page(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<ResourceParams, FormError>,
    ) -> Answer {
        if let Err(error) = self.ingress().registry().probe().await {
            return self.unavailable(viewer, &error);
        }
        // The path's name as it was sent, made a `ResourceName` once, here:
        // text that is no name is a Resource that is not there.
        let Ok(typed) = ResourceName::new(name) else {
            return admin_pages::no_resource(viewer, name);
        };
        let read = match self.resources().inspect_one(&typed).await {
            Ok(read) => AdminResourcePage::from(read),
            Err(problem) => return self.resource_problem(viewer, name, problem),
        };
        let notice = resource_notice(query.ok());
        admin_pages::resource_page(
            viewer,
            &read,
            StatusCode::OK,
            notice.as_ref(),
            &admin_pages::GrantForm::default(),
        )
    }

    /// `POST /admin/resources/<name>/grants`: the change `POST
    /// /v1/resources/<name>/grants` makes, through the same write
    /// ([`crate::resources::Resources::write_grant`]): its checks, records
    /// and bounds are not written twice. `write` to everyone is made only
    /// with the Resource's name typed in `confirm`, as the API asks it.
    pub(super) async fn set_grant(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        body: PageForm,
    ) -> Answer {
        let Some(administrator) = viewer.admin else {
            return admin_pages::not_an_administrator(viewer);
        };
        // The path's name as it was sent, made a `ResourceName` once, here.
        let Ok(typed) = ResourceName::new(name) else {
            return admin_pages::no_resource(viewer, name);
        };
        let Some(resource) = (match self.resources().find(&typed).await {
            Ok(found) => found,
            Err(error) => return self.unavailable(viewer, &error),
        }) else {
            return admin_pages::no_resource(viewer, name);
        };
        let bytes = match body.bytes().await {
            Ok(bytes) => bytes,
            Err(refused) => return form_not_taken(viewer, name, &refused),
        };
        let GrantRead { fields, twice } = match grant_form(&bytes) {
            Ok(read) => read,
            Err(refused) => return form_not_taken(viewer, name, &refused),
        };
        let given_twice = |field: &str| twice.contains(&field);
        let GrantFields {
            kind,
            who,
            access,
            confirm,
        } = fields;
        let chosen = kind.as_deref().and_then(EntryKind::of);
        let kind_error = match chosen {
            Some(_) => None,
            None if given_twice("kind") => {
                Some("The form gives whom to give access twice: choose once.")
            }
            None => Some(
                "Choose whom to give access: a Group, a person by email address or by user id, or everyone who can sign in.",
            ),
        };
        // What was typed, kept for the page that shows it again.
        let who_typed = who.clone().unwrap_or_default();
        let asked = match chosen {
            Some(_) if given_twice("who") => {
                Err(WhoWords("The form gives whom twice: give it once."))
            }
            Some(kind) => asked_of(kind, who),
            None => Err(WhoWords("")),
        };
        let level = access.as_deref().and_then(authz::AccessLevel::of);
        let target = level.and_then(|level| crate::resources::GrantLevel::new(&resource, level));
        let access_error = match &target {
            Some(_) => None,
            _ if resource.kind == crate::resources::ResourceKind::Storage => {
                Some("A Storage Resource has two levels, read and write: choose one of them.")
            }
            _ => Some("Access is Structure, Read or Write: choose one of those."),
        };
        let who_error = match (&asked, kind_error) {
            (Err(words), None) => Some(words.0),
            _ => None,
        };
        let (Ok(asked), None, Some(target)) = (asked, access_error, target) else {
            return self
                .grant_form_again(
                    viewer,
                    &resource.name,
                    name,
                    &admin_pages::GrantForm {
                        kind: chosen,
                        who: if given_twice("who") {
                            String::new()
                        } else {
                            who_typed
                        },
                        access,
                        kind_error: kind_error.map(str::to_owned),
                        who_error: who_error.map(str::to_owned),
                        access_error: access_error.map(str::to_owned),
                        who_points: admin_pages::WhoPoints::Nowhere,
                    },
                    StatusCode::BAD_REQUEST,
                )
                .await;
        };
        // `write` to everyone: the Resource's name typed again, or the page
        // that asks for it (`GrantLevel::confirm`).
        // `confirm` given twice is a wrong name, shown empty.
        let typed = if given_twice("confirm") {
            Some("")
        } else {
            confirm.as_deref()
        };
        let confirmed = match target.confirm(asked, typed) {
            crate::resources::Confirmation::Ready(confirmed) => confirmed,
            crate::resources::Confirmation::Needed => {
                return pages::see_other(&DashboardPath::EveryoneWrite(name).to_string());
            }
            crate::resources::Confirmation::Wrong => {
                return admin_pages::everyone_write(
                    viewer,
                    name,
                    StatusCode::BAD_REQUEST,
                    &admin_pages::ConfirmForm {
                        typed: typed.unwrap_or_default().to_owned(),
                        error: Some("Type the Resource's name exactly, as it is written above."),
                    },
                );
            }
        };
        let level = confirmed.level();
        match self
            .resources()
            .write_grant(administrator, crate::resources::GrantWrite::Set(confirmed))
            .await
        {
            Ok(GrantWritten::Written(change)) => {
                let changed = if !change.changed {
                    GrantNotice::Nothing
                } else if change.was.is_none() {
                    GrantNotice::Granted
                } else {
                    GrantNotice::Changed
                };
                pages::see_other(&format!(
                    "{}?changed={}&{}",
                    DashboardPath::AdminResource(name),
                    changed.word(),
                    holder_query(&change.holder)
                ))
            }
            Ok(GrantWritten::AmbiguousEmail(email)) => {
                admin_pages::ambiguous_email(viewer, name, &email)
            }
            Ok(GrantWritten::UnknownGroup(_)) => {
                self.grant_form_again(
                    viewer,
                    &resource.name,
                    name,
                    &admin_pages::GrantForm {
                        kind: chosen,
                        who: who_typed,
                        access: Some(level.word().to_owned()),
                        kind_error: None,
                        who_error: Some(admin_pages::UNKNOWN_GROUP_WORDS.to_owned()),
                        access_error: None,
                        who_points: admin_pages::WhoPoints::ToGroups,
                    },
                    // The API's `422` `unknown-group`.
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
                .await
            }
            Ok(GrantWritten::TooMany) => admin_pages::resource_not_taken(
                viewer,
                name,
                StatusCode::CONFLICT,
                "too-many",
                "The Resource holds the 1,000 Grants it may hold: revoke one that is no longer needed before giving another.",
            ),
            Ok(GrantWritten::NoSuchResource) => admin_pages::no_resource(viewer, name),
            Ok(GrantWritten::Unknown) => admin_pages::resource_finding_out(viewer, name),
            Ok(GrantWritten::Busy) => admin_pages::resource_busy(viewer, name),
            Err(error) => {
                self.database_failed(&error);
                admin_pages::write_unavailable(viewer, name)
            }
        }
    }

    /// The Resource's page again, `400`, with the Grant form as it was sent
    /// and what was not taken beside its fields.
    async fn grant_form_again(
        &self,
        viewer: &Viewer<'_>,
        resource: &ResourceName,
        name: &str,
        form: &admin_pages::GrantForm,
        status: StatusCode,
    ) -> Answer {
        let read = match self.resources().inspect_one(resource).await {
            Ok(read) => AdminResourcePage::from(read),
            Err(problem) => return self.resource_problem(viewer, name, problem),
        };
        admin_pages::resource_page(viewer, &read, status, None, form)
    }

    /// `GET /admin/resources/<name>/everyone-write`: the page that asks for
    /// the Resource's name before everyone is given `write`.
    pub(super) async fn everyone_write_page(&self, viewer: &Viewer<'_>, name: &str) -> Answer {
        let Ok(typed) = ResourceName::new(name) else {
            return admin_pages::no_resource(viewer, name);
        };
        match self.resources().find(&typed).await {
            Ok(Some(_)) => admin_pages::everyone_write(
                viewer,
                name,
                StatusCode::OK,
                &admin_pages::ConfirmForm::default(),
            ),
            Ok(None) => admin_pages::no_resource(viewer, name),
            Err(error) => self.unavailable(viewer, &error),
        }
    }

    /// What a revoke's query or form names: exactly one holder, an address
    /// resolved as the API resolves it; `Err` is the page to answer.
    async fn revoke_holder(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        asked: Option<RevokeParams>,
    ) -> Result<Named, Box<Answer>> {
        let Some(Ok(asked)) = asked.map(RevokeParams::holder) else {
            return Err(Box::new(admin_pages::revoke_malformed(viewer, name)));
        };
        match self.resources().resolved(asked).await {
            Ok(Resolved::Named(named)) => Ok(named),
            Ok(Resolved::Ambiguous(email)) => {
                Err(Box::new(admin_pages::ambiguous_email(viewer, name, &email)))
            }
            Ok(Resolved::NotAnAddress) => {
                Err(Box::new(admin_pages::revoke_malformed(viewer, name)))
            }
            // The address could not be looked up, so nothing was sent: a
            // change's `503`, which says so.
            Err(error) => {
                self.database_failed(&error);
                Err(Box::new(admin_pages::resource_not_taken(
                    viewer,
                    name,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "The platform database cannot be reached, so the address could not be looked up and nothing was changed: try again shortly.",
                )))
            }
        }
    }

    /// `GET /admin/resources/<name>/revoke?<kind>=<value>`: the page that
    /// names the holder and the Resource and asks.
    pub(super) async fn confirm_revoke(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<RevokeParams, FormError>,
    ) -> Answer {
        if let Err(error) = self.ingress().registry().probe().await {
            return self.unavailable(viewer, &error);
        }
        // The path's name as it was sent, made a `ResourceName` once, here.
        let Ok(typed) = ResourceName::new(name) else {
            return admin_pages::no_resource(viewer, name);
        };
        let read = match self.resources().inspect_one(&typed).await {
            Ok(read) => AdminResourcePage::from(read),
            Err(problem) => return self.resource_problem(viewer, name, problem),
        };
        let holder = match self.revoke_holder(viewer, name, query.ok()).await {
            Ok(holder) => holder,
            Err(page) => return *page,
        };
        let held = read.grants.iter().find(|grant| grant.holder == holder);
        admin_pages::confirm_revoke(viewer, &read, &holder, held)
    }

    /// `POST /admin/resources/<name>/revoke`: the change `DELETE
    /// /v1/resources/<name>/grants?<who>` makes, through the same write.
    pub(super) async fn revoke(&self, viewer: &Viewer<'_>, name: &str, body: PageForm) -> Answer {
        let Some(administrator) = viewer.admin else {
            return admin_pages::not_an_administrator(viewer);
        };
        // The path's name as it was sent, made a `ResourceName` once, here.
        let Ok(typed) = ResourceName::new(name) else {
            return admin_pages::no_resource(viewer, name);
        };
        let Some(resource) = (match self.resources().find(&typed).await {
            Ok(found) => found,
            Err(error) => return self.unavailable(viewer, &error),
        }) else {
            return admin_pages::no_resource(viewer, name);
        };
        let form = match body.fields::<RevokeParams>().await {
            Ok(form) => Some(form),
            // A form that is not read (a field twice, a broken escape) names
            // no holder.
            Err(Unread::Fields(_)) => None,
            Err(refused) => return form_not_taken(viewer, name, &refused),
        };
        let holder = match self.revoke_holder(viewer, name, form).await {
            Ok(holder) => holder,
            Err(page) => return *page,
        };
        // Resolved above in its own statement: no worse than inside the write, which reads `users`
        // before it locks the row too; either way a binding in flight answers "nothing changed".
        match self
            .resources()
            .write_grant(
                administrator,
                crate::resources::GrantWrite::Revoke {
                    resource: &resource,
                    asked: Asked::Entry(holder),
                },
            )
            .await
        {
            Ok(GrantWritten::Written(change)) => pages::see_other(&format!(
                "{}?changed={}&{}",
                DashboardPath::AdminResource(name),
                if change.changed {
                    GrantNotice::Revoked
                } else {
                    GrantNotice::Nothing
                }
                .word(),
                holder_query(&change.holder)
            )),
            Ok(GrantWritten::AmbiguousEmail(email)) => {
                admin_pages::ambiguous_email(viewer, name, &email)
            }
            Ok(GrantWritten::NoSuchResource) => admin_pages::no_resource(viewer, name),
            Ok(GrantWritten::Unknown) => admin_pages::resource_finding_out(viewer, name),
            Ok(GrantWritten::Busy) => admin_pages::resource_busy(viewer, name),
            // The API's `422` `unknown-group`, in the Grants' refusal page.
            Ok(GrantWritten::UnknownGroup(holder)) => {
                admin_pages::unknown_group(viewer, name, &holder)
            }
            Ok(GrantWritten::TooMany) => admin_pages::resource_not_taken(
                viewer,
                name,
                StatusCode::CONFLICT,
                "too-many",
                "The Resource holds the 1,000 Grants it may hold: revoke one that is no longer needed.",
            ),
            Err(error) => {
                self.database_failed(&error);
                admin_pages::write_unavailable(viewer, name)
            }
        }
    }

    /// One record of a platform database that did not answer, as the API's
    /// own `503` writes.
    fn database_failed(&self, error: &crate::platform_db::DbError) {
        crate::log::report(&crate::platform_db::PlatformDatabaseFailed {
            error: error.to_string(),
        });
    }

    /// `GET /admin/outbound`: the list from memory, as `GET
    /// /v1/outbound-hosts` answers it, once the platform database is seen
    /// to answer (a page of the Dashboard tells nothing while it cannot).
    pub(super) async fn outbound_page(&self, viewer: &Viewer<'_>) -> Answer {
        if let Err(error) = self.ingress().registry().probe().await {
            return self.unavailable(viewer, &error);
        }
        let entries = self.api().outbound_entries();
        admin_pages::outbound(viewer, &entries)
    }

    /// `GET /admin/installation`: what `GET /v1/installation` answers, and
    /// with OIDC the connection as `GET /v1/oidc` reads it.
    pub(super) async fn installation_page(
        &self,
        viewer: &Viewer<'_>,
        query: Result<InstallationParams, FormError>,
    ) -> Answer {
        // A notice the page does not know is no notice.
        let notice = query
            .ok()
            .and_then(|q| q.changed)
            .and_then(|word| AdministratorsNotice::of(&word));
        self.installation_with(
            viewer,
            StatusCode::OK,
            notice,
            &AdministratorForm::default(),
        )
        .await
    }

    /// The installation's page: the facts of `GET /v1/installation`, the
    /// administrators' list, the form that adds to it (as `form` holds it),
    /// and with OIDC the connection and how people's Groups were read.
    async fn installation_with(
        &self,
        viewer: &Viewer<'_>,
        status: StatusCode,
        notice: Option<AdministratorsNotice>,
        form: &AdministratorForm,
    ) -> Answer {
        let Some(facts) = self.api().installation_facts() else {
            return pages::unavailable(viewer);
        };
        let connection = if facts.sign_in == crate::sign_in::SignInWay::Oidc {
            let connection = match self.api().oidc_connection().await {
                Ok(connection) => connection,
                Err(error) => return self.unavailable(viewer, &error),
            };
            let counts = match self.api().groups_counts().await {
                Ok(counts) => counts,
                Err(error) => return self.unavailable(viewer, &error),
            };
            let notes = match self.api().directory_notes().await {
                Ok(notes) => notes,
                Err(error) => return self.unavailable(viewer, &error),
            };
            connection.map(|stored| admin_pages::ConnectionShown {
                stored,
                counts,
                notes,
            })
        } else {
            None
        };
        let list = match self.api().administrators().list().await {
            Ok(list) => list,
            Err(error) => return self.unavailable(viewer, &error),
        };
        let records = if connection.is_some() {
            Records::Kept
        } else {
            Records::NotKept
        };
        let limits = self.api().limits_shown();
        let retention = self.api().retention_shown();
        admin_pages::installation(
            viewer,
            status,
            &admin_pages::InstallationShown {
                domain: facts.domain,
                sign_in: facts.sign_in,
                address: facts.sign_in_address.as_deref(),
                connection: connection.as_ref(),
                administrators: &list,
                records,
                notice,
                form,
                limits: &limits,
                retention: &retention,
            },
        )
    }

    /// `POST /admin/administrators`: the change `POST /v1/administrators`
    /// makes with the one entry in `add`.
    pub(super) async fn add_administrator(&self, viewer: &Viewer<'_>, body: PageForm) -> Answer {
        self.change_administrators(viewer, body, Side::Add).await
    }

    /// `POST /admin/administrators/remove`: the change `POST
    /// /v1/administrators` makes with the one entry in `remove`.
    pub(super) async fn remove_administrator(&self, viewer: &Viewer<'_>, body: PageForm) -> Answer {
        self.change_administrators(viewer, body, Side::Remove).await
    }

    async fn change_administrators(
        &self,
        viewer: &Viewer<'_>,
        body: PageForm,
        side: Side,
    ) -> Answer {
        let bytes = match body.bytes().await {
            Ok(bytes) => bytes,
            Err(Unread::TimedOut) => {
                return admin_pages::administrators_not_changed(
                    viewer,
                    StatusCode::REQUEST_TIMEOUT,
                    "timed-out",
                    "The form did not arrive in time: send it again.",
                );
            }
            Err(_) => {
                return admin_pages::administrators_not_changed(
                    viewer,
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    "The form could not be read: send it again, with less.",
                );
            }
        };
        let Ok(form) = administrator_form(&bytes) else {
            // A broken escape, or bytes that are no UTF-8: the form cannot
            // be read at all, which is not a field's error.
            return admin_pages::administrators_not_changed(
                viewer,
                StatusCode::BAD_REQUEST,
                "malformed",
                "The form could not be read: a value in it is not written as a form writes it. Send it again from the page.",
            );
        };
        // What was typed, kept for the page that shows it again when the
        // Group of the platform named is not there.
        let form_again = AdministratorForm {
            kind: form.kind.clone(),
            who: form.who.clone(),
            kind_error: None,
            who_error: None,
        };
        let asked = match form.asked() {
            Ok(asked) => asked,
            Err(refused) => {
                return self
                    .installation_with(viewer, StatusCode::BAD_REQUEST, None, &refused)
                    .await;
            }
        };
        let change = match side {
            Side::Add => Change {
                add: vec![asked],
                remove: Vec::new(),
            },
            Side::Remove => Change {
                add: Vec::new(),
                remove: vec![asked],
            },
        };
        match self.api().change_administrators(viewer.user, change).await {
            Ok(made) => {
                let notice = match (side, made.changed()) {
                    (_, false) => AdministratorsNotice::Nothing,
                    (Side::Add, true) => AdministratorsNotice::Added,
                    (Side::Remove, true) => AdministratorsNotice::Removed,
                };
                pages::see_other(&format!(
                    "{}?changed={}",
                    DashboardPattern::Installation.word(),
                    notice.word()
                ))
            }
            Err(ApiError::Database(error)) => {
                self.database_failed(&error);
                admin_pages::administrators_not_changed(
                    viewer,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "The platform could not reach its database, so it cannot tell whether the list was changed: look at the installation's page again shortly.",
                )
            }
            Err(ApiError::UnknownGroup(_)) => {
                let again = AdministratorForm {
                    who_error: Some(admin_pages::UNKNOWN_GROUP_WORDS),
                    ..form_again
                };
                self.installation_with(viewer, StatusCode::UNPROCESSABLE_ENTITY, None, &again)
                    .await
            }
            Err(refused) => admin_pages::administrators_not_changed(
                viewer,
                refused.status(),
                refused.reason().word(),
                &refused.message(),
            ),
        }
    }

    /// `GET /admin/administrators/remove?<kind>=<value>`: the page that
    /// asks before an entry is removed; of an entry not on the list, that,
    /// with no form.
    pub(super) async fn confirm_remove_administrator(
        &self,
        viewer: &Viewer<'_>,
        query: Result<WhoParams, FormError>,
    ) -> Answer {
        let asked = query.ok().and_then(|query| query.named());
        let Some(named) = asked else {
            return admin_pages::administrators_not_changed(
                viewer,
                StatusCode::BAD_REQUEST,
                "malformed",
                "This address does not name an entry of the administrators' list: give one of user, group or email, once.",
            );
        };
        let list = match self.api().administrators().list().await {
            Ok(list) => list,
            Err(error) => return self.unavailable(viewer, &error),
        };
        let found = list.iter().find(|entry| same_entry(&entry.named, &named));
        admin_pages::confirm_remove_administrator(viewer, &named, found)
    }
}

/// Which side of a change a form of the administrators' list is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Add,
    Remove,
}

/// Whether `kept` is the entry `asked` names: an address compared letter
/// case ignored.
fn same_entry(kept: &Named, asked: &Named) -> bool {
    match (kept, asked) {
        (Named::Pending(kept), Named::Pending(asked)) => kept.is(asked.as_str()),
        _ => kept == asked,
    }
}

words! {
    /// What `?changed=` on the installation's page says of a change of the
    /// administrators' list.
    AdministratorsNotice {
        Added => "added",
        Removed => "removed",
        Nothing => "nothing",
    }
}

/// The query of the installation's page.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct InstallationParams {
    changed: Option<String>,
}

/// The query of the page that asks before an entry of the administrators'
/// list is removed: exactly one of the three.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct WhoParams {
    user: Option<UserId>,
    group: Option<Group>,
    #[serde(rename = "platform-group")]
    platform_group: Option<Group>,
    email: Option<String>,
}

impl WhoParams {
    /// The entry it names, when it names exactly one that is one.
    fn named(self) -> Option<Named> {
        match (self.user, self.group, self.platform_group, self.email) {
            (Some(id), None, None, None) => Some(Named::User(id)),
            (None, Some(group), None, None) => Some(Named::Group(group)),
            (None, None, Some(group), None) => Some(Named::PlatformGroup(group)),
            (None, None, None, Some(email)) => Address::from_owned(email).ok().map(Named::Pending),
            _ => None,
        }
    }
}

/// The kind of a form of the administrators' list, read alone.
#[derive(serde::Deserialize)]
struct KindField {
    kind: Option<String>,
}

/// The `who` of a form of the administrators' list, read alone.
#[derive(serde::Deserialize)]
struct WhoField {
    who: Option<String>,
}

/// A form of the administrators' list as it was sent: each field read on
/// its own from the same bytes (one given twice is as if it were not
/// given, and the other keeps its value), and the errors beside them.
#[derive(Debug, Default)]
pub(crate) struct AdministratorForm {
    pub(crate) kind: Option<String>,
    pub(crate) who: String,
    pub(crate) kind_error: Option<&'static str>,
    pub(crate) who_error: Option<&'static str>,
}

/// A form that cannot be read at all: a broken escape, or bytes that are
/// no UTF-8.
struct Unreadable;

/// One field of a form read alone: its value, or `true` when it is given
/// twice; [`Unreadable`] when the form cannot be read at all.
fn field_once<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<Option<T>, Unreadable> {
    match fields_of::<T>(bytes) {
        Ok(found) => Ok(Some(found)),
        Err(Unread::Fields(FormError::Twice(_))) => Ok(None),
        Err(_) => Err(Unreadable),
    }
}

/// The fields of a form of the administrators' list.
fn administrator_form(bytes: &[u8]) -> Result<AdministratorForm, Unreadable> {
    let (kind, kind_twice) = match field_once::<KindField>(bytes)? {
        Some(found) => (found.kind, false),
        None => (None, true),
    };
    let (who, who_twice) = match field_once::<WhoField>(bytes)? {
        Some(found) => (found.who, false),
        None => (None, true),
    };
    let mut form = AdministratorForm {
        kind_error: None,
        who_error: None,
        // Copied once, into the page that shows it again.
        who: who.clone().unwrap_or_default(),
        kind: kind.clone(),
    };
    let kind = kind.as_deref().and_then(EntryKind::of);
    form.kind_error = match kind {
        Some(EntryKind::User | EntryKind::Group | EntryKind::PlatformGroup | EntryKind::Email) => {
            None
        }
        _ if kind_twice => Some("The form gives what to add twice: give it once."),
        _ => Some(
            "Choose what to add: an email address, a user id, a Group from the directory or a Group of the platform.",
        ),
    };
    if form.kind_error.is_none() {
        form.who_error = match (kind, who.as_deref()) {
            _ if who_twice => Some("The form gives who twice: give it once."),
            (_, None) => Some("Give who: an email address, a user id or a Group."),
            (Some(EntryKind::User), Some(id)) if UserId::new(id).is_err() => Some(
                "A user id is 1 to 256 bytes without a control character, as `vibe whoami` shows it.",
            ),
            (Some(EntryKind::Group), Some(group)) if Group::new(group).is_err() => Some(
                "A Group is 1 to 256 bytes without a control character, written exactly as the company's directory names it.",
            ),
            (Some(EntryKind::PlatformGroup), Some(group)) if Group::new(group).is_err() => {
                Some("A Group's name is 1 to 256 bytes of UTF-8 without a control character.")
            }
            (Some(EntryKind::Email), Some(email)) if Address::check(email).is_err() => Some(
                "An email address has exactly one @, with something on each side of it, and at most 256 bytes.",
            ),
            _ => None,
        };
    } else if who_twice {
        form.who_error = Some("The form gives who twice: give it once.");
    }
    Ok(form)
}

impl AdministratorForm {
    /// What the form asks, or the form with its errors.
    fn asked(self) -> Result<Asked, Self> {
        if self.kind_error.is_some() || self.who_error.is_some() {
            return Err(self);
        }
        let asked = match self.kind.as_deref().and_then(EntryKind::of) {
            Some(EntryKind::User) => UserId::new(&self.who)
                .ok()
                .map(|id| Asked::Entry(Named::User(id))),
            Some(EntryKind::Group) => Group::new(&self.who)
                .ok()
                .map(|g| Asked::Entry(Named::Group(g))),
            Some(EntryKind::PlatformGroup) => Group::new(&self.who)
                .ok()
                .map(|g| Asked::Entry(Named::PlatformGroup(g))),
            // Copied once, into the change.
            Some(EntryKind::Email) => Some(Asked::Email(self.who.clone())),
            Some(EntryKind::Everyone) | None => None,
        };
        asked.ok_or(self)
    }
}

/// The filters as the form holds them again: white space dropped; a time as
/// a `datetime-local` field holds it, in UTC.
fn typed(params: &LogParams) -> Typed {
    fn trimmed(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim)
    }
    // Owned copies of what was typed (each at most what one address
    // holds): the page writes them back into its form.
    let mut typed = Typed::default();
    if let Some(value) = trimmed(&params.user) {
        value.clone_into(&mut typed.user);
    }
    if let Some(value) = trimmed(&params.application) {
        value.clone_into(&mut typed.application);
    }
    if let Some(value) = trimmed(&params.resource) {
        value.clone_into(&mut typed.resource);
    }
    if let Some(value) = trimmed(&params.host) {
        value.clone_into(&mut typed.host);
    }
    if let Some(value) = trimmed(&params.outcome) {
        value.clone_into(&mut typed.outcome);
    }
    for (value, slot, quoted) in [
        (
            trimmed(&params.since),
            &mut typed.since,
            &mut typed.since_typed,
        ),
        (
            trimmed(&params.until),
            &mut typed.until,
            &mut typed.until_typed,
        ),
    ] {
        let Some(value) = value else { continue };
        let held = as_rfc3339(value)
            .and_then(|t| Timestamp::parse_asked(&t))
            .map(datetime_local);
        match held {
            Some(held) => *slot = held,
            None => value.clone_into(quoted),
        }
    }
    typed
}

/// The filters read as the API reads them: an empty value (white space
/// dropped) is a filter not given (but `before`, which no field sends); a
/// time as a `datetime-local` field sends it is read in UTC.
fn asked(params: LogParams) -> Result<LogQuery, LogProblem> {
    let mut kept = std::collections::BTreeMap::new();
    for crate::api::Given {
        filter: name,
        value,
    } in params.given()
    {
        let Some(value) = value else { continue };
        let value = value.trim();
        if value.is_empty() && name != LogFilter::Before {
            continue;
        }
        let value = match name {
            LogFilter::Since | LogFilter::Until => {
                as_rfc3339(value).unwrap_or_else(|| value.to_owned())
            }
            _ => value.to_owned(),
        };
        kept.insert(name, value);
    }
    LogQuery::of_filters(kept)
}

/// A time as RFC 3339 the API takes: as given when it is; else as a
/// browser's `datetime-local` field sends it (`YYYY-MM-DDTHH:MM`, with
/// seconds, with a fraction of up to six digits), read as UTC.
fn as_rfc3339(text: &str) -> Option<String> {
    if Timestamp::parse_asked(text).is_some() {
        return Some(text.to_owned());
    }
    [format!("{text}Z"), format!("{text}:00Z")]
        .into_iter()
        .find(|t| Timestamp::parse_asked(t).is_some())
}

/// A time as a `datetime-local` field holds it, in UTC:
/// `YYYY-MM-DDTHH:MM:SS`, to the second, its fraction cut (not rounded):
/// the field shows no finer time, and none fits it at 320 pixels.
fn datetime_local(time: Timestamp) -> String {
    let crate::calendar::Civil {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = time.civil();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

/// The field a refused filter is beside, and words saying what was wrong
/// and what is taken.
fn field_error(problem: &LogProblem, typed: &Typed) -> (LogFilter, String) {
    let quoted = |text: &str| {
        if text.is_empty() {
            String::new()
        } else {
            format!(" \u{201c}{text}\u{201d}")
        }
    };
    match problem {
        LogProblem::Repeated(name) => (
            // A repeated name that is no filter (nothing the page's query names
            // is not one) is shown beside no field, as before.
            LogFilter::of(name).unwrap_or(LogFilter::Limit),
            "This filter is given twice in the address: give it once.".to_owned(),
        ),
        LogProblem::Order => (
            LogFilter::Until,
            "\u{201c}Before\u{201d} must be later than \u{201c}From\u{201d}.".to_owned(),
        ),
        LogProblem::Unfit(LogFilter::User) => (
            LogFilter::User,
            "A user id is 1 to 256 bytes, without control characters.".to_owned(),
        ),
        LogProblem::Unfit(LogFilter::Application) => (
            LogFilter::Application,
            "An Application's name is 1 to 63 lower-case letters, digits and hyphens.".to_owned(),
        ),
        LogProblem::Unfit(LogFilter::Resource) => (
            LogFilter::Resource,
            "A Resource's name is lower-case letters, digits and underscores.".to_owned(),
        ),
        LogProblem::Unfit(LogFilter::Outcome) => (
            LogFilter::Outcome,
            "Choose an outcome: allowed, refused, failed or unfinished.".to_owned(),
        ),
        LogProblem::Unfit(LogFilter::Host) => (
            LogFilter::Host,
            "A host is a name or an address, with its port when it is not 443, as the list writes one (api.example.com, api.example.com:8443, [2001:db8::7])."
                .to_owned(),
        ),
        LogProblem::Unfit(LogFilter::Since) => (
            LogFilter::Since,
            format!(
                "The time{} cannot be read: give a day and a time in UTC, such as 2026-11-21T09:30.",
                quoted(&typed.since_typed)
            ),
        ),
        LogProblem::Unfit(LogFilter::Until) => (
            LogFilter::Until,
            format!(
                "The time{} cannot be read: give a day and a time in UTC, such as 2026-11-21T09:30.",
                quoted(&typed.until_typed)
            ),
        ),
        LogProblem::Unfit(LogFilter::Before | LogFilter::Limit) => (
            LogFilter::Before,
            "This address does not name a place in the Operation log.".to_owned(),
        ),
    }
}

/// The page of a Resource's form that was not taken because its body could
/// not be read: too large, late or cut.
fn form_not_taken(viewer: &Viewer<'_>, name: &str, problem: &Unread) -> Answer {
    match problem {
        Unread::TooLarge => admin_pages::resource_not_taken(
            viewer,
            name,
            StatusCode::BAD_REQUEST,
            "malformed",
            "The form is larger than 4 KiB: send it again with less.",
        ),
        Unread::TimedOut => admin_pages::resource_not_taken(
            viewer,
            name,
            StatusCode::REQUEST_TIMEOUT,
            "timed-out",
            "The form did not arrive in time: send it again.",
        ),
        Unread::Unreadable | Unread::NotAForm | Unread::Fields(_) => {
            admin_pages::resource_not_taken(
                viewer,
                name,
                StatusCode::BAD_REQUEST,
                "malformed",
                "The form could not be read: send it again.",
            )
        }
    }
}

/// The notice a change leads to: `?changed=` with exactly one of `group=`,
/// `user=`, `email=` and `everyone=true`, as the address gives them; any
/// other value, no holder, two, or one that is none of its kind has no
/// notice.
fn resource_notice(query: Option<ResourceParams>) -> Option<admin_pages::Noticed> {
    let found = query?;
    let changed = GrantNotice::of(found.changed.as_deref()?)?;
    let asked = found.holder.holder().ok()?;
    let holder = asked.named();
    Some(admin_pages::Noticed { changed, holder })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_of_a_datetime_local_field_is_read_as_utc() {
        assert_eq!(
            as_rfc3339("2026-11-21T10:00").as_deref(),
            Some("2026-11-21T10:00:00Z")
        );
        assert_eq!(
            as_rfc3339("2026-11-21T10:00:05").as_deref(),
            Some("2026-11-21T10:00:05Z")
        );
        assert_eq!(
            as_rfc3339("2026-11-21T10:00:05.123456").as_deref(),
            Some("2026-11-21T10:00:05.123456Z")
        );
        assert_eq!(
            as_rfc3339("2026-11-21T10:00:05+01:00").as_deref(),
            Some("2026-11-21T10:00:05+01:00")
        );
        assert_eq!(as_rfc3339("2026-11-21T10:00:05.1234567"), None);
        assert_eq!(as_rfc3339("yesterday"), None);
    }

    #[test]
    fn a_time_is_held_as_a_datetime_local_field_holds_it_in_utc_to_the_second() {
        let at = |text| Timestamp::parse_asked(text).unwrap_or(Timestamp::from_unix_seconds(0));
        assert_eq!(
            datetime_local(at("2026-11-21T10:00:05.123456+01:00")),
            "2026-11-21T09:00:05"
        );
        // The fraction is cut, not rounded.
        assert_eq!(
            datetime_local(at("2026-11-21T09:00:05.999999Z")),
            "2026-11-21T09:00:05"
        );
        assert_eq!(
            datetime_local(at("2024-02-29T23:59:59Z")),
            "2024-02-29T23:59:59"
        );
        assert_eq!(
            datetime_local(at("1970-01-01T00:00:00Z")),
            "1970-01-01T00:00:00"
        );
    }
}

#[cfg(test)]
mod grant_form_tests {
    use super::*;
    use crate::page_input::{ReadLeaving, read_pairs_leaving_repeats};

    #[test]
    fn an_access_given_twice_keeps_the_others() {
        let GrantRead { fields, twice } =
            grant_form(b"kind=group&who=ok&access=read&access=write").expect("read");
        assert_eq!(fields.kind.as_deref(), Some("group"));
        assert_eq!(fields.who.as_deref(), Some("ok"));
        assert_eq!(fields.access, None);
        assert_eq!(twice, ["access"]);
    }

    #[test]
    fn a_who_given_twice_is_named_and_keeps_the_access() {
        let GrantRead { fields, twice } =
            grant_form(b"kind=group&who=a&access=read&who=b").expect("read");
        assert_eq!(fields.who, None);
        assert_eq!(fields.access.as_deref(), Some("read"));
        assert_eq!(twice, ["who"]);
    }

    #[test]
    fn a_broken_escape_is_refused_and_other_fields_are_ignored() {
        assert!(grant_form(b"kind=group&who=%zz&access=read").is_err());
        let GrantRead { fields, twice } =
            grant_form(b"kind=group&who=g&access=read&x=1&x=2").expect("read");
        assert_eq!(
            (fields.who.as_deref(), fields.access.as_deref()),
            (Some("g"), Some("read"))
        );
        assert!(twice.is_empty());
    }

    #[test]
    fn a_holder_is_written_as_one_member_of_the_query() {
        use crate::resources::Group;
        assert_eq!(
            holder_query(&Named::Group(Group::from("a b&c"))),
            "group=a+b%26c"
        );
        assert_eq!(holder_query(&Named::Everyone), "everyone=true");
    }

    #[test]
    fn the_log_filters_not_repeated_keep_their_values() {
        let ReadLeaving { read, left } =
            read_pairs_leaving_repeats::<LogParams>("user=u&outcome=a&outcome=b&host=h&user=v")
                .expect("read");
        assert_eq!(left, ["outcome", "user"]);
        assert_eq!(read.host.as_deref(), Some("h"));
        assert_eq!(read.user, None);
        assert_eq!(read.outcome, None);
        assert!(read_pairs_leaving_repeats::<LogParams>("user=%zz&user=a").is_err());
    }
}
