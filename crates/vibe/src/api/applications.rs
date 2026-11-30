use std::borrow::Cow;

use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::forms::{
    CONTRIBUTORS_FORM, CREATE_FORM, CreateApplication, FormProblem, GO_BACK_FORM, Object,
    SHARING_FORM, VERSION_FORM, read_change, read_go_back, read_version,
};
use super::query::{logs_query, versions_limit};
use super::wire::{EmailEntry, EmailOnly, Extras, Listed, MigrationFailed, MigrationRefused};
use super::{
    ADMIN_READ_TIME, Api, no_application, not_a_contributor, not_a_contributor_of_lists,
    not_a_reader_of_versions, not_shared,
};
use crate::answer::Answer;
use crate::log;
use crate::platform_db::DbError;
use crate::registry::{
    ApplicationRecord, Change, Changed, Created, Disabled, Entry, List, Listing, MAX_CONTRIBUTORS,
    MAX_SHARED_WITH, NameProblem, Named, Sent, Standing, VersionRecord, WentBack, check_name,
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

/// An Application as the API answers it.
#[derive(Serialize)]
struct ApplicationView<'a> {
    name: &'a str,
    description: Option<&'a str>,
    address: String,
    contributors: Vec<EntryView<'a>>,
    /// `None` (null) to someone who is neither a Contributor nor a
    /// Platform administrator.
    shared_with: Option<Vec<EntryView<'a>>>,
    /// Whether the asker is a Contributor.
    contributor: bool,
    serving_version: Option<u64>,
    latest_version: Option<u64>,
    created_by: &'a str,
    created_at: &'a str,
    /// Null when it is not disabled.
    disabled: Option<DisabledView<'a>>,
}

/// The answer of a change of a list: the Application as it is after, and
/// the entries this request added and removed, as kept.
#[derive(Serialize)]
struct ChangedView<'a> {
    #[serde(flatten)]
    application: ApplicationView<'a>,
    added: Vec<EntryView<'a>>,
    removed: Vec<EntryView<'a>>,
}

/// What an entry names: `user`, `group` or `everyone: true`, one of them.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct NamedView<'a> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    everyone: Option<bool>,
}

impl<'a> NamedView<'a> {
    fn of(named: &'a Named) -> Self {
        let (user, group, everyone) = match named {
            Named::User(id) => (Some(Cow::Borrowed(id.as_str())), None, None),
            Named::Group(group) => (None, Some(Cow::Borrowed(group.as_str())), None),
            Named::Everyone => (None, None, Some(true)),
        };
        Self {
            user,
            group,
            everyone,
        }
    }
}

/// A member that is absent, null or text, told apart: `None` when it is
/// absent (it is not written), `Some(None)` when it is null.
fn present<'de, 'a, D>(deserializer: D) -> Result<Option<Option<Cow<'a, str>>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|text| Some(text.map(Cow::Owned)))
}

/// An entry of a list as the API answers it: what it names; a person's
/// `name` and `email` (each null when not known); who added it and when.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct EntryView<'a> {
    #[serde(flatten)]
    named: NamedView<'a>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    name: Option<Option<Cow<'a, str>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    email: Option<Option<Cow<'a, str>>>,
    added_by: Cow<'a, str>,
    added_at: Cow<'a, str>,
}

impl<'a> EntryView<'a> {
    pub(super) fn of(entry: &'a Entry) -> Self {
        let person = matches!(entry.named, Named::User(_));
        let text = |text: &'a Option<String>| text.as_deref().map(Cow::Borrowed);
        Self {
            named: NamedView::of(&entry.named),
            name: person.then(|| text(&entry.name)),
            email: person.then(|| text(&entry.email)),
            added_by: Cow::Borrowed(&entry.added_by),
            added_at: Cow::Borrowed(&entry.added_at),
        }
    }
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

/// Entries in a message: `the person <id>`, `the Group <Group>`,
/// `everyone`, each quoted as JSON quotes it, joined by commas.
fn described(entries: &[Entry]) -> String {
    let mut text = String::new();
    for (n, entry) in entries.iter().enumerate() {
        if n > 0 {
            text.push_str(", ");
        }
        match &entry.named {
            Named::User(id) => text.push_str(&format!("the person {id:?}")),
            Named::Group(group) => text.push_str(&format!("the Group {group:?}")),
            Named::Everyone => text.push_str("everyone"),
        }
    }
    text
}

/// A Version as the API answers it.
#[derive(Serialize)]
struct VersionView<'a> {
    application: &'a str,
    number: u64,
    declared_access: &'a Value,
    git_commit: &'a str,
    bundle_sha256: &'a str,
    migrations: &'a Value,
    structures: &'a Value,
    created_by: &'a str,
    created_at: &'a str,
}

impl<'a> VersionView<'a> {
    fn of(version: &'a VersionRecord) -> Self {
        Self {
            application: &version.application,
            number: version.number,
            declared_access: &version.declared_access,
            git_commit: &version.git_commit,
            bundle_sha256: &version.bundle_sha256,
            migrations: &version.migrations,
            structures: &version.structures,
            created_by: &version.created_by,
            created_at: &version.created_at,
        }
    }
}

#[derive(Serialize)]
struct VersionsView<'a> {
    versions: Vec<VersionView<'a>>,
}

/// An Application in `GET /v1/applications`.
#[derive(Serialize)]
struct ListedApplicationView<'a> {
    name: &'a str,
    description: Option<&'a str>,
    address: String,
    contributor: bool,
    serving_version: Option<u64>,
    /// Whether a Platform administrator has disabled it.
    disabled: bool,
}

#[derive(Serialize)]
struct ListedApplicationsView<'a> {
    applications: Vec<ListedApplicationView<'a>>,
}

/// A disable in force, as the API answers it.
#[derive(Serialize)]
pub(super) struct DisabledView<'a> {
    since: &'a str,
    by: &'a str,
}

impl<'a> DisabledView<'a> {
    pub(super) fn of(disabled: &'a Disabled) -> Self {
        Self {
            since: &disabled.since,
            by: &disabled.by,
        }
    }
}

/// The answer of a disable or an enable: the Application as it is after,
/// and whether this request changed it.
#[derive(Serialize)]
struct SwitchedView<'a> {
    #[serde(flatten)]
    application: ApplicationView<'a>,
    changed: bool,
}

/// What a refused Version's message says of the one serving: that it
/// still serves when one does, nothing when none does.
fn still_serves(serving: Option<u64>) -> String {
    serving
        .map(|n| format!(" and Version {n} still serves"))
        .unwrap_or_default()
}

impl Api {
    pub(super) async fn applications(
        &self,
        user: &User,
        method: &Method,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        if method == Method::GET {
            let listed = self.registry.listed_for(user, Listing::All).await?;
            let view = ListedApplicationsView {
                applications: listed
                    .iter()
                    .map(|a| ListedApplicationView {
                        name: &a.name,
                        description: a.description.as_deref(),
                        address: format!("{}.{}", a.name, self.domain),
                        contributor: a.contributor,
                        serving_version: a.serving_version,
                        disabled: a.disabled_since.is_some(),
                    })
                    .collect(),
            };
            return Ok(Answer::json(StatusCode::OK, &view));
        }
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "GET or POST"));
        }
        let request = match CreateApplication::read(body) {
            Ok(request) => request,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), CREATE_FORM)),
        };
        match check_name(&request.name) {
            Ok(()) => {}
            Err(NameProblem::Invalid) => {
                return Ok(Answer::error(
                    StatusCode::BAD_REQUEST,
                    "invalid-name",
                    "an Application's name is its subdomain: use 1 to 63 lower-case letters, digits and hyphens, not starting or ending with a hyphen, and not starting with xn--",
                ));
            }
            Err(NameProblem::Reserved) => {
                return Ok(Answer::error(
                    StatusCode::BAD_REQUEST,
                    "reserved-name",
                    &format!(
                        "this name is one of the platform's own ({}): choose another",
                        crate::origin::reserved_names_text()
                    ),
                ));
            }
        }
        let created = self
            .registry
            .create_application(&request.name, request.description.as_deref(), &user.id)
            .await?;
        Ok(match created {
            Created::Created(application) => {
                Answer::json(StatusCode::CREATED, &self.view(&application, user))
            }
            Created::NameTaken => Answer::error(
                StatusCode::CONFLICT,
                "name-taken",
                "an Application with this name exists: choose another name",
            ),
        })
    }

    /// `GET /v1/applications/<name>`: by whoever can open it, and by a
    /// Platform administrator (blackbox/CONTRACT.md, "Contributors and
    /// sharing: On the platform's API").
    pub(super) async fn application(
        &self,
        user: &User,
        method: &Method,
        name: &str,
    ) -> Result<Answer, DbError> {
        let Some(application) = self.find(name).await? else {
            return Ok(no_application());
        };
        if method != Method::GET {
            return Ok(Answer::method_not_allowed(method, "GET"));
        }
        if !application.can_open(user) && !self.is_administrator(user) {
            return Ok(not_shared());
        }
        Ok(Answer::json(StatusCode::OK, &self.view(&application, user)))
    }

    /// What `user` may do with `name`; `None` for no such Application,
    /// also for a name no Application can have, without asking the
    /// database.
    async fn standing(&self, name: &str, user: &User) -> Result<Option<Standing>, DbError> {
        if check_name(name).is_err() {
            return Ok(None);
        }
        self.registry.standing(name, user).await
    }

    /// Whether `user` may read the Application's Versions and its logs: a
    /// Contributor, and a Platform administrator. Someone it is only
    /// shared with uses it and does not read how it is made.
    fn may_read(&self, standing: Standing, user: &User) -> bool {
        standing.contributor || self.is_administrator(user)
    }

    /// `POST /v1/applications/<name>/contributors` and `.../sharing`
    /// (blackbox/CONTRACT.md, "Contributors and sharing: On the platform's
    /// API"): by a Contributor. Refused, in order: `not-found`,
    /// `method-not-allowed`, `not-a-contributor`, `malformed`; then the
    /// change's own refusals ([`Api::list_changed`], which the Dashboard's
    /// changes go through too).
    pub(super) async fn change_list(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        list: List,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(no_application());
        };
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "POST"));
        }
        let form = match list {
            List::Contributors => CONTRIBUTORS_FORM,
            List::SharedWith => SHARING_FORM,
        };
        let made = match self
            .list_changed(user, name, standing, read_change(body, list))
            .await?
        {
            ListChanged::NoSuchApplication => return Ok(no_application()),
            ListChanged::NotAContributor => return Ok(not_a_contributor_of_lists()),
            ListChanged::Malformed(problem) => {
                return Ok(Answer::malformed(&problem.message(), form));
            }
            ListChanged::Made(made) => made,
        };
        Ok(match made {
            Changed::Changed {
                application,
                added,
                removed,
            } => Answer::json(
                StatusCode::OK,
                &ChangedView {
                    application: self.view(&application, user),
                    added: added.iter().map(EntryView::of).collect(),
                    removed: removed.iter().map(EntryView::of).collect(),
                },
            ),
            Changed::SameInBoth(person) => Answer::malformed(
                &format!(
                    "the person {person:?} is both in add and in remove (once by user id, once by email)"
                ),
                form,
            ),
            Changed::NoSuchApplication => no_application(),
            Changed::NotAContributor => not_a_contributor_of_lists(),
            Changed::UnknownEmail(email) => Answer::refusal(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown-email",
                &format!(
                    "nobody who signed in here has the email {email:?}: name the person by their user id instead (`vibe whoami` shows it to them), or ask them to sign in once; nothing was changed"
                ),
                Extras::Email(EmailEntry {
                    entry: EmailOnly { email },
                }),
            ),
            Changed::AmbiguousEmail(email) => Answer::refusal(
                StatusCode::CONFLICT,
                "ambiguous-email",
                &format!(
                    "more than one person who signed in here has the email {email:?}: name the one you mean by their user id (`vibe whoami` shows it to them); nothing was changed"
                ),
                Extras::Email(EmailEntry {
                    entry: EmailOnly { email },
                }),
            ),
            Changed::LastContributor(removed) => Answer::refusal(
                StatusCode::CONFLICT,
                "last-contributor",
                &format!(
                    "removing {} would leave the Application with no Contributor: add another Contributor first (or in the same request); nothing was changed",
                    described(&removed)
                ),
                Extras::Entries(Listed {
                    entries: removed.iter().map(EntryView::of).collect(),
                }),
            ),
            Changed::TooMany(added) => {
                let (most, what) = match list {
                    List::Contributors => (MAX_CONTRIBUTORS, "Contributors"),
                    List::SharedWith => (MAX_SHARED_WITH, "entries of whom it is shared with"),
                };
                Answer::refusal(
                    StatusCode::CONFLICT,
                    "too-many",
                    &format!(
                        "adding {} would give the Application more than {most} {what}: remove some in the same request, or share with a Group in place of many people; nothing was changed",
                        described(&added)
                    ),
                    Extras::Entries(Listed {
                        entries: added.iter().map(EntryView::of).collect(),
                    }),
                )
            }
        })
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
        self.list_changed(user, name, standing, change).await
    }

    /// The part of a change of a list after the Application was found: by
    /// a Contributor, of a change that could be read; made by the registry
    /// ([`Registry::change`]), and recorded in the program's log when it
    /// changed something.
    async fn list_changed(
        &self,
        user: &User,
        name: &str,
        standing: Standing,
        change: Result<Change, FormProblem>,
    ) -> Result<ListChanged, DbError> {
        if !standing.contributor {
            return Ok(ListChanged::NotAContributor);
        }
        let change = match change {
            Ok(change) => change,
            Err(problem) => return Ok(ListChanged::Malformed(problem)),
        };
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
        Ok(ListChanged::Made(made))
    }

    pub(super) async fn versions(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        query: Option<&str>,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(no_application());
        };
        if method == Method::GET {
            if !self.may_read(standing, user) {
                return Ok(not_a_reader_of_versions());
            }
            let Some(limit) = versions_limit(query) else {
                return Ok(Answer::error(
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    "the parameters are not the ones asked for: ?limit is a whole number from 1 to 1000, at most once",
                ));
            };
            let Some(versions) = self.registry.versions(name, limit).await? else {
                return Ok(no_application());
            };
            let versions = VersionsView {
                versions: versions.iter().map(VersionView::of).collect(),
            };
            return Ok(Answer::json(StatusCode::OK, &versions));
        }
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "GET or POST"));
        }
        if !standing.contributor {
            return Ok(not_a_contributor());
        }
        let version = match read_version(body) {
            Ok(version) => version,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), VERSION_FORM)),
        };
        Ok(
            match self.registry.send_version(name, version, user).await? {
                Sent::Sent(version) => {
                    Answer::json(StatusCode::CREATED, &VersionView::of(&version))
                }
                Sent::NoSuchApplication => no_application(),
                Sent::NotAContributor => not_a_contributor(),
                Sent::Diverged => Answer::error(
                    StatusCode::CONFLICT,
                    "migrations-diverged",
                    "the Version's migrations do not begin with exactly the previous Version's (the same names and texts, in the same order): send the Application's whole history of migrations, with new ones only at the end",
                ),
                Sent::MigrationFailed {
                    migration,
                    code,
                    message,
                    serving,
                } => Answer::refusal(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "migration-failed",
                    &format!(
                        "the migration {migration:?} failed in the database ({code}): nothing was applied{}; correct it and send the Version again",
                        still_serves(serving)
                    ),
                    Extras::MigrationFailed(MigrationFailed {
                        migration,
                        code,
                        database_message: message,
                    }),
                ),
                Sent::MigrationRefused {
                    migration,
                    rule,
                    message,
                    serving,
                } => Answer::refusal(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "migration-refused",
                    &format!(
                        "the migration {migration:?} breaks the platform's rule {rule}: {message}. Nothing was applied{}",
                        still_serves(serving)
                    ),
                    Extras::MigrationRefused(MigrationRefused {
                        migration,
                        rule: rule.to_owned(),
                    }),
                ),
                Sent::Busy => Answer::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "too many Versions are being applied at once on the platform: nothing of this one was applied; send it again shortly",
                ),
                Sent::OwnDatabaseUnavailable { step, cause } => {
                    log::record(
                        "own-database-failed",
                        json!({ "application": name, "step": step.words, "code": cause.sqlstate() }),
                    );
                    Answer::error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        "the platform could not prepare the Application's own database: nothing was applied; try again shortly",
                    )
                }
                Sent::OwnDatabaseNotServed => Answer::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the Application's own database is not served now, so nothing of this Version was applied or recorded: the program was started without the installation's key, or the own database's passwords cannot be read. A Platform administrator starts the program with VIBE_SECRET_KEY (32 random bytes in base64); with another key, the own database gets new passwords at its next use, and the Version can be sent again",
                ),
                Sent::NoSecretKey => Answer::error(
                    StatusCode::CONFLICT,
                    "no-secret-key",
                    "a first Version makes the Application's own database, whose role passwords are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY (32 random bytes in base64, as `openssl rand -base64 32` makes them), then send the Version again",
                ),
            },
        )
    }

    pub(super) async fn version(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        number: Option<u64>,
    ) -> Result<Answer, DbError> {
        // Who may read is decided before anything is said of a Version,
        // so that its `not-found` tells nobody else how many there are:
        // to them `method-not-allowed`, then `not-a-contributor`. To a
        // reader, `not-found` comes first, as for any path.
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(no_application());
        };
        if !self.may_read(standing, user) {
            if method != Method::GET {
                return Ok(Answer::method_not_allowed(method, "GET"));
            }
            return Ok(not_a_reader_of_versions());
        }
        let version = match number {
            Some(number) => self.registry.version(name, number).await?,
            None => None,
        };
        let Some(version) = version else {
            return Ok(Answer::not_found(
                "no such Version: list the Application's Versions at /v1/applications/<name>/versions",
            ));
        };
        if method != Method::GET {
            return Ok(Answer::method_not_allowed(method, "GET"));
        }
        Ok(Answer::json(StatusCode::OK, &VersionView::of(&version)))
    }

    /// `POST /v1/applications/<name>/go-back` (blackbox/CONTRACT.md,
    /// "Going back, on the platform's API"): by a Contributor only; a
    /// Platform administrator who is not one is refused as anyone else.
    pub(super) async fn go_back(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(no_application());
        };
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "POST"));
        }
        if !standing.contributor {
            return Ok(Answer::error(
                StatusCode::FORBIDDEN,
                "not-a-contributor",
                "you are not a Contributor of this Application, and only its Contributors may change which Version serves: ask one of them",
            ));
        }
        let (from, to) = match read_go_back(body) {
            Ok(asked) => asked,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), GO_BACK_FORM)),
        };
        Ok(match self.registry.go_back(name, from, to).await? {
            WentBack::WentBack {
                migrations_not_undone,
            } => {
                log::record(
                    "went-back",
                    json!({ "application": name, "user": &user.id, "from": from, "to": to }),
                );
                Answer::json(
                    StatusCode::OK,
                    &json!({
                        "application": name,
                        "serving_version": to,
                        "was": from,
                        "migrations_not_undone": migrations_not_undone,
                    }),
                )
            }
            WentBack::ServingChanged(serving) => Answer::error(
                StatusCode::CONFLICT,
                "serving-changed",
                &match serving {
                    Some(serving) => format!(
                        "Version {from} is not the serving Version: Version {serving} serves now (someone deployed or went back meanwhile). Look at the Application's Versions, then go back from Version {serving} if that is still what you want; nothing was changed"
                    ),
                    None => "the Application has no Version, so none serves and there is nothing to go back from; nothing was changed".to_owned(),
                },
            ),
            WentBack::NoPreviousVersion => Answer::error(
                StatusCode::CONFLICT,
                "no-previous-version",
                &format!(
                    "Version {from} serves and it is the Application's first: there is no Version before it, so nothing to go back to; nothing was changed"
                ),
            ),
        })
    }

    /// `GET /v1/applications/<name>/logs` (blackbox/CONTRACT.md, "Logs, on
    /// the platform's API"): by a Contributor or a Platform administrator.
    pub(super) async fn logs(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        query: Option<&str>,
    ) -> Result<Answer, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(no_application());
        };
        if method != Method::GET {
            return Ok(Answer::method_not_allowed(method, "GET"));
        }
        if !self.may_read(standing, user) {
            return Ok(Answer::error(
                StatusCode::FORBIDDEN,
                "not-a-contributor",
                "you are not a Contributor of this Application, and only its Contributors and Platform administrators may read its logs: ask one of its Contributors",
            ));
        }
        let Some(query) = logs_query(query) else {
            return Ok(Answer::error(
                StatusCode::BAD_REQUEST,
                "malformed",
                "the parameters are not the ones asked for: ?limit is a whole number from 1 to 1000, ?after a cursor the API gave (an entry's id, or next), ?request a request's x-vm-request-id; each at most once",
            ));
        };
        let page = self.logs.read(name, &query).await?;
        Ok(Answer::json(StatusCode::OK, &page))
    }

    /// `POST /v1/applications/<name>/disable` (`disable`) and `/enable`, by
    /// a Platform administrator (blackbox/CONTRACT.md, "Disabling and
    /// enabling, on the platform's API"). Each read and the write within
    /// [`ADMIN_READ_TIME`].
    pub(super) async fn disable(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        disable: bool,
        body: &[u8],
    ) -> Answer {
        if check_name(name).is_err() {
            return no_application();
        }
        let found =
            match tokio::time::timeout(ADMIN_READ_TIME, self.registry.application(name)).await {
                Ok(Ok(found)) => found,
                Ok(Err(error)) => return Answer::unavailable(&error),
                Err(_) => {
                    return Answer::unavailable(&DbError::timed_out(
                        "reading the Application",
                        ADMIN_READ_TIME,
                    ));
                }
            };
        if found.is_none() {
            return no_application();
        }
        if method != Method::POST {
            return Answer::method_not_allowed(method, "POST");
        }
        if !body.trim_ascii().is_empty()
            && let Err(problem) = Object::read(body)
        {
            return Answer::malformed(&problem.message(), "nothing, or {}");
        }
        match self.switch(user, name, disable).await {
            Ok(Some((application, changed))) => Answer::json(
                StatusCode::OK,
                &SwitchedView {
                    application: self.view(&application, user),
                    changed,
                },
            ),
            // Gone meanwhile.
            Ok(None) => no_application(),
            Err(error) => Answer::unavailable(&error),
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
            name: &application.name,
            description: application.description.as_deref(),
            address: format!("{}.{}", application.name, self.domain),
            contributors: application.contributors.iter().map(EntryView::of).collect(),
            shared_with: sees_sharing
                .then(|| application.shared_with.iter().map(EntryView::of).collect()),
            contributor,
            serving_version: application.serving_version,
            latest_version: application.latest_version,
            created_by: &application.created_by,
            created_at: &application.created_at,
            disabled: application.disabled.as_ref().map(DisabledView::of),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use serde_json::json;

    use super::{EntryView, NamedView, present};
    use crate::answer::{ErrorBody, ErrorWords};
    use crate::api::wire::{Extras, Listed, Refusal};

    fn entry(
        name: Option<Option<&'static str>>,
        email: Option<Option<&'static str>>,
    ) -> EntryView<'static> {
        EntryView {
            named: NamedView {
                user: Some(Cow::Borrowed("u1")),
                group: None,
                everyone: None,
            },
            name: name.map(|n| n.map(Cow::Borrowed)),
            email: email.map(|n| n.map(Cow::Borrowed)),
            added_by: Cow::Borrowed("u0"),
            added_at: Cow::Borrowed("2026-01-01T00:00:00Z"),
        }
    }

    /// A member that is null is written null; one that is absent is not
    /// written; one that is there is text. Read back, each is as it was.
    #[test]
    fn a_name_that_is_null_an_email_that_is_absent_and_both_there_round_trip() {
        let cases = [
            (
                entry(Some(None), None),
                json!({"user": "u1", "name": null,
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00Z"}),
            ),
            (
                entry(None, Some(None)),
                json!({"user": "u1", "email": null,
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00Z"}),
            ),
            (
                entry(Some(Some("Ada")), Some(Some("a@b.test"))),
                json!({"user": "u1", "name": "Ada", "email": "a@b.test",
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00Z"}),
            ),
        ];
        for (view, wire) in cases {
            assert_eq!(serde_json::to_value(&view).expect("written"), wire);
            let read: EntryView<'static> = serde_json::from_value(wire).expect("read");
            assert_eq!(read, view);
        }
    }

    #[test]
    fn the_helper_tells_null_from_text_and_a_missing_member_stays_none() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Holder {
            #[serde(default, deserialize_with = "present")]
            member: Option<Option<Cow<'static, str>>>,
        }
        let read =
            |wire: serde_json::Value| -> Holder { serde_json::from_value(wire).expect("read") };
        assert_eq!(read(json!({})).member, None);
        assert_eq!(read(json!({"member": null})).member, Some(None));
        assert_eq!(
            read(json!({"member": "x"})).member,
            Some(Some(Cow::Borrowed("x")))
        );
    }

    #[test]
    fn last_contributor_and_too_many_carry_their_entries() {
        for reason in ["last-contributor", "too-many"] {
            let body = ErrorBody {
                error: ErrorWords {
                    reason: reason.to_owned(),
                    message: "m".to_owned(),
                    extras: Extras::Entries(Listed {
                        entries: vec![entry(Some(None), Some(Some("a@b.test")))],
                    }),
                },
            };
            let wire = serde_json::to_value(&body).expect("written");
            assert_eq!(
                wire["error"]["entries"][0],
                json!({"user": "u1", "name": null, "email": "a@b.test",
                    "added_by": "u0", "added_at": "2026-01-01T00:00:00Z"})
            );
            let read: Refusal = serde_json::from_value(wire).expect("read");
            assert_eq!(read.reason, reason);
            assert_eq!(
                read.extras,
                Extras::Entries(Listed {
                    entries: vec![entry(Some(None), Some(Some("a@b.test")))],
                })
            );
        }
    }
}
