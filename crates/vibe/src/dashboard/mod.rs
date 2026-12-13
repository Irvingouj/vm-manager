//! The Dashboard, at `dashboard.<domain>` (blackbox/CONTRACT.md, "The
//! Dashboard"): the first page an employee sees. Pages of the platform's
//! own, with links and forms and no script ([`pages`]).
//!
//! Its routes are registered once, in [`routes::routes`] (ADR 0030): the gate
//! signs a request to it in as an Application's is (with OIDC the session is
//! an Application session named [`DASHBOARD_NAME`],
//! crate::oidc::signs_in_to; with the stand-in its headers), refuses one from
//! another origin, and, for a path under `/admin`, one from anyone but a
//! Platform administrator, before the path, the method or the body decides
//! anything; the handlers are the methods of [`Ingress`] below:
//!
//! - `GET /`: the list. Exactly what `GET /v1/applications` answers the
//!   User, read by the same query of the registry
//!   ([`Registry::listed_for`], one page of it), then what each of the
//!   page's Applications shows besides ([`Registry::shown`], one query for
//!   the whole page: its serving Version's declared Resources and its first
//!   20 Contributors with the count of all).
//! - `GET /applications/<name>`: one Application, to whoever can open it
//!   and to a Platform administrator, as the API's `GET
//!   /v1/applications/<name>` (the same registry read and the same rule).
//! - `POST /applications/<name>/sharing`: a form that is turned into the
//!   change `POST /v1/applications/<name>/sharing` makes, and made by the
//!   API's own code (crate::api's `change_sharing`): the same rules, the
//!   same refusals, the same `sharing-changed` record.
//!
//! A User's access to each declared Resource comes from the Grants in
//! memory (crate::resources); those memory does not know now are read back
//! as the API's paths read them, within one limit for the whole page, and
//! shown `unknown` while they cannot be told.
//!
//! Statements on the platform database for a page (beside the session's,
//! with OIDC): the person's name (with OIDC only), then for the list the
//! page of the listing and, when it holds an Application, the query of
//! what the page shows: four at most, whatever the number of Applications
//! on it. For one Application: the registry's read of it (two), and the
//! query of what it shows (one).

mod admin;
mod admin_pages;
mod groups;
mod pages;
mod path;

pub use path::everyone_write as everyone_write_page;
pub(crate) mod routes;
#[cfg(test)]
pub(crate) mod routes_tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use authz::AccessLevel;
use bytes::Bytes;
use http_body_util::Full;
use hyper::Response;

use crate::api::wire::ShareKind;
use crate::api::{AdminRead, ListChanged, MAX_ENTRY_BYTES, Which};
use crate::ingress::Ingress;
use crate::origin::AUTH_NAME;
use crate::page_input::{FormError, FormProblem as Unread, PageForm};
use crate::registry::ApplicationName;
use crate::registry::{Asked, Change, Changed, List, Listing, Named};
use crate::resource_name::Group;
use crate::resources::{Resource, read_back_deadline};
use crate::user::{User, UserId};
use pages::{Notice, Refusal, Viewer};
use path::DashboardPath;
use routes::Standing;

/// How many Applications a page of the list holds.
const PAGE_SIZE: i64 = 100;

/// The highest `?page=`.
const MAX_PAGE: i64 = 10_000;

type Answer = Response<Full<Bytes>>;

/// What the page shows of a User's standing with one declared Resource.
pub(crate) struct Seen {
    /// The Resource, when one of that name is registered.
    resource: Option<Arc<Resource>>,
    /// The level they hold (`None` inside: no Grant); `None` while memory
    /// cannot tell.
    held: Option<Option<AccessLevel>>,
}

/// A form of the Dashboard's, read: what it asks for.
struct ShareForm {
    share: bool,
    asked: Asked,
}

impl Ingress {
    /// Whom a page says the person is signed in as: with OIDC their name,
    /// read for it (when that fails, the page shows the id alone), and the
    /// sign-in address's sign-out; the stand-in keeps no record of people
    /// and has no sign-out.
    pub(crate) async fn standing(&self, user: User, port: Option<u16>) -> Standing {
        let admin = self.api.administrator_standing(&user);
        if self.oidc.as_ref().is_some_and(|o| o.connected().is_some()) {
            let name = self
                .registry
                .person_name(user.id.as_str())
                .await
                .ok()
                .flatten();
            let sign_out = format!(
                "{}{}",
                self.public
                    .origin(&format!("{AUTH_NAME}.{}", self.domain), port),
                crate::oidc::path::OidcPattern::SignOut.word()
            );
            Standing {
                user,
                name,
                sign_out: Some(sign_out),
                admin,
            }
        } else {
            Standing {
                user,
                name: None,
                sign_out: None,
                admin,
            }
        }
    }

    /// An Application's address as a browser reaches it, with the path `/`.
    fn open_address(&self, name: &str, port: Option<u16>) -> String {
        format!(
            "{}/",
            self.public.origin(&format!("{name}.{}", self.domain), port)
        )
    }

    /// `GET /`.
    pub(crate) async fn list(
        &self,
        viewer: &Viewer<'_>,
        query: Result<ListParams, FormError>,
        port: Option<u16>,
    ) -> Answer {
        let Some(page) = page_of(query) else {
            return pages::bad_page(viewer);
        };
        let offset = (page - 1) * PAGE_SIZE;
        // One more than a page: whether there is a next one.
        let listing = Listing::Paged {
            limit: PAGE_SIZE + 1,
            offset,
        };
        let mut listed = match self.registry.listed_for(viewer.user, listing).await {
            Ok(Ok(listed)) => listed,
            // The members of the Groups of the platform are not known now.
            Ok(Err(crate::registry::GroupsUnknown)) => return pages::unavailable(viewer),
            Err(error) => return self.unavailable(viewer, &error),
        };
        let more = if listed.len() > usize::try_from(PAGE_SIZE).unwrap_or(usize::MAX) {
            pages::Next::Page
        } else {
            pages::Next::End
        };
        listed.truncate(usize::try_from(PAGE_SIZE).unwrap_or(usize::MAX));
        let names: Vec<&str> = listed.iter().map(|a| a.name.as_str()).collect();
        let shown = if names.is_empty() {
            HashMap::new()
        } else {
            match self.registry.shown(&names, 0).await {
                Ok(shown) => shown,
                Err(error) => return self.unavailable(viewer, &error),
            }
        };
        let declared: BTreeSet<&str> = shown
            .values()
            .flat_map(|s| s.declared.resources.keys().map(String::as_str))
            .collect();
        let seen = self.seen(viewer.user, declared).await;
        let blocks: Vec<pages::Block<'_>> = listed
            .iter()
            .map(|listed| {
                let shown = shown.get(&listed.name);
                pages::Block {
                    name: &listed.name,
                    description: listed.description.as_deref(),
                    relation: if listed.contributor {
                        pages::Relation::Contributor
                    } else {
                        pages::Relation::Shared
                    },
                    serving: listed.serving_version,
                    open: listed
                        .serving_version
                        .map(|_| self.open_address(&listed.name, port)),
                    address: None,
                    contributors: Vec::new(),
                    declared: shown.map(|s| &s.declared),
                    seen: &seen,
                    disabled: listed.disabled_since,
                    admin: None,
                }
            })
            .collect();
        pages::list(viewer, &blocks, page, more)
    }

    /// `GET /applications/<name>`: by whoever can open it, and by a
    /// Platform administrator, as `GET /v1/applications/<name>`.
    pub(crate) async fn application(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<NoticeParams, FormError>,
        port: Option<u16>,
    ) -> Answer {
        let user = viewer.user;
        let Ok(typed) = ApplicationName::new(name) else {
            return pages::no_application(viewer, name);
        };
        let record = match self.registry.application(&typed).await {
            Ok(Some(record)) => record,
            Ok(None) => return pages::no_application(viewer, name),
            Err(error) => return self.unavailable(viewer, &error),
        };
        // Never refused or shown on a guess: an entry naming a Group of the
        // platform whose members memory does not know, or an
        // administrators' list memory does not know, is the page's `503`.
        let membership = self.registry.membership();
        let (Ok(contributor), Ok(opens)) = (
            known(record.contributes(user, &membership)),
            known(record.opens_to(user, &membership)),
        ) else {
            return pages::unavailable(viewer);
        };
        let administrator = match self.api.administrator_standing(user) {
            crate::administrators::Standing::Administrator => true,
            crate::administrators::Standing::NotAnAdministrator => false,
            crate::administrators::Standing::NotKnown => return pages::unavailable(viewer),
        };
        if !opens && !administrator {
            return pages::not_shared(viewer, &typed);
        }
        let shown = match self.registry.shown(&[name], 0).await {
            Ok(shown) => shown,
            Err(error) => return self.unavailable(viewer, &error),
        };
        // A Platform administrator sees its usage: one reading of every
        // Application, as `GET /v1/admin/applications` answers it.
        let usage = if administrator {
            match self
                .api
                .read_every_application(Which::Named(&typed), 1)
                .await
            {
                Ok(read) => match read.rows.first() {
                    Some(row) => Some((row.requests, row.users)),
                    None => return pages::no_application(viewer, name),
                },
                Err(AdminRead::Busy) => return admin_pages::busy_card(viewer),
                Err(AdminRead::TooLong(error) | AdminRead::Failed(error)) => {
                    return self.unavailable(viewer, &error);
                }
            }
        } else {
            None
        };
        let declared = shown.get(name).map(|s| &s.declared);
        let records = viewer.records_people();
        let seen = self
            .seen(
                user,
                declared
                    .into_iter()
                    .flat_map(|d| d.resources.keys().map(String::as_str))
                    .collect(),
            )
            .await;
        // A Platform administrator it is not shared with reads it, and is
        // offered nothing that would be refused.
        let relation = if contributor {
            pages::Relation::Contributor
        } else if opens {
            pages::Relation::Shared
        } else {
            pages::Relation::None
        };
        let block = pages::Block {
            name: &record.name,
            description: record.description.as_deref(),
            relation,
            serving: record.serving_version,
            open: record
                .serving_version
                .filter(|_| opens)
                .map(|_| self.open_address(&record.name, port)),
            address: Some(
                self.public
                    .origin(&format!("{}.{}", record.name, self.domain), port),
            ),
            contributors: record
                .contributors
                .iter()
                .map(|e| pages::Person::of(&e.named, e.shown_name(), e.email.as_deref(), records))
                .collect(),
            declared,
            seen: &seen,
            disabled: record.disabled.as_ref().map(|d| d.since),
            admin: usage.map(|(requests, users)| pages::AdminSees {
                requests,
                users,
                disabled_by: record.disabled.as_ref().map(|d| d.by.as_str()),
            }),
        };
        let shared: Option<Vec<pages::Person<'_>>> = (contributor || administrator).then(|| {
            record
                .shared_with
                .iter()
                .map(|e| pages::Person::of(&e.named, e.shown_name(), e.email.as_deref(), records))
                .collect()
        });
        pages::application(
            viewer,
            &block,
            shared.as_deref(),
            notice_of(
                query.ok(),
                if administrator {
                    Notices::Administrator
                } else {
                    Notices::Anyone
                },
            ),
        )
    }

    /// `POST /applications/<name>/sharing`: the change the API makes, by
    /// its own code; `303` to the Application's page when made.
    pub(crate) async fn sharing(&self, viewer: &Viewer<'_>, name: &str, body: PageForm) -> Answer {
        // The body is read before anything is decided, bounded; what is
        // wrong with it is told after `not-found` and `not-a-contributor`.
        let form = match body.read::<ShareFields>().await {
            Ok(fields) => share_form(fields),
            Err(Unread::TimedOut) => {
                return pages::refused(viewer, name, &Refusal::TimedOut);
            }
            Err(Unread::TooLarge | Unread::Unreadable) => Err(FormProblem::TooLarge),
            Err(Unread::NotAForm) => Err(FormProblem::NotAForm),
            Err(Unread::Fields(error)) => Err(FormProblem::of(&error)),
        };
        let share = form.as_ref().map_or(true, |f| f.share);
        // The API's list-changing code takes its own problem; what the
        // page's reader said goes to it as the sentence it is.
        let change = form.map_err(|problem| crate::api::FormProblem::Page(problem.to_string()));
        let change = change.map(|form| {
            let (add, remove) = if form.share {
                (vec![form.asked], Vec::new())
            } else {
                (Vec::new(), vec![form.asked])
            };
            Change {
                list: List::SharedWith,
                add,
                remove,
            }
        });
        // A name no Application can have is the `404` the API's list-changing
        // code answered for it.
        let Ok(typed) = ApplicationName::new(name) else {
            return pages::refused(viewer, name, &Refusal::NotFound);
        };
        let made = match self.api.change_sharing(viewer.user, &typed, change).await {
            Ok(made) => made,
            Err(error) => {
                crate::log::report(&crate::platform_db::PlatformDatabaseFailed {
                    error: error.to_string(),
                });
                return pages::refused(viewer, name, &Refusal::Unavailable);
            }
        };
        let refusal = match made {
            ListChanged::NoSuchApplication | ListChanged::Made(Changed::NoSuchApplication) => {
                Refusal::NotFound
            }
            ListChanged::NotAContributor | ListChanged::Made(Changed::NotAContributor) => {
                Refusal::NotAContributor
            }
            ListChanged::GroupsUnknown | ListChanged::Made(Changed::GroupsUnknown) => {
                Refusal::Unavailable
            }
            ListChanged::Malformed(problem) => Refusal::Malformed(problem.to_string()),
            ListChanged::Made(Changed::Changed { added, removed, .. }) => {
                let changed = match (added.is_empty(), removed.is_empty()) {
                    (true, true) => Notice::Nothing,
                    _ if share => Notice::Shared,
                    _ => Notice::Unshared,
                };
                return pages::see_other(&format!(
                    "{}?changed={}",
                    DashboardPath::Application(name),
                    changed.word()
                ));
            }
            ListChanged::Made(Changed::AmbiguousEmail(email)) => Refusal::AmbiguousEmail(email),
            ListChanged::Made(Changed::UnknownGroup(named)) => {
                Refusal::UnknownGroup(named.stored_name().to_owned())
            }
            ListChanged::Made(Changed::TooMany(_)) => Refusal::TooMany,
            // Neither can come of one entry of whom it is shared with;
            // said as the API would say them, all the same.
            ListChanged::Made(Changed::LastContributor(_)) => Refusal::LastContributor,
            ListChanged::Made(Changed::SameInBoth(_)) => {
                Refusal::Malformed("The same person is both shared with and unshared.".to_owned())
            }
        };
        pages::refused(viewer, name, &refusal)
    }

    /// The `503` page of a read of the platform database that failed.
    fn unavailable(&self, viewer: &Viewer<'_>, error: &crate::platform_db::DbError) -> Answer {
        crate::log::report(&crate::platform_db::PlatformDatabaseFailed {
            error: error.to_string(),
        });
        pages::unavailable(viewer)
    }

    /// The User's standing with each of `names`, from the Grants in memory:
    /// those memory does not know now are read back first, as the API's
    /// paths read them, all within one limit ([`crate::resources::READ_BACK_WAIT`]); each is
    /// read at most once.
    async fn seen<'n>(&self, user: &User, names: BTreeSet<&'n str>) -> BTreeMap<&'n str, Seen> {
        let groups = user.group_names();
        let deadline = read_back_deadline();
        let mut seen = BTreeMap::new();
        for name in names {
            let Some(resource) = self.resources.get(name) else {
                seen.insert(
                    name,
                    Seen {
                        resource: None,
                        held: Some(None),
                    },
                );
                continue;
            };
            if !resource.grants_known() {
                self.resources.read_back(&resource, deadline).await;
            }
            let held = resource.with_grants(
                user.id.as_str(),
                &groups,
                &self.resources.membership(),
                |grants, platform_groups| {
                    authz::held(
                        authz::Whom {
                            user: user.id.as_str(),
                            groups: &groups,
                            platform_groups,
                        },
                        grants,
                    )
                    .map(|held| held.level)
                },
            );
            seen.insert(
                name,
                Seen {
                    resource: Some(resource),
                    held,
                },
            );
        }
        seen
    }
}

/// The query of `GET /`.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct ListParams {
    page: Option<String>,
}

/// The query of an Application's page.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct NoticeParams {
    changed: Option<String>,
}

/// `?page=`: a whole number from 1 to [`MAX_PAGE`], written in digits; 1
/// without it. `None` for anything else, a query that is not read (a parameter
/// given twice, a broken escape) included.
fn page_of(query: Result<ListParams, FormError>) -> Option<i64> {
    let Some(given) = query.ok()?.page else {
        return Some(1);
    };
    if given.is_empty() || given.len() > 5 || !given.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    given
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=MAX_PAGE).contains(n))
}

/// Whose notices are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notices {
    Anyone,
    Administrator,
}

/// `?changed=`: the notice a change leads to; any other value, or a query
/// that is not read, is ignored. `disabled` and `enabled` are a Platform
/// administrator's (`Notices::Administrator`) only.
fn notice_of(query: Option<NoticeParams>, notices: Notices) -> Option<Notice> {
    match Notice::of(query?.changed?.as_str())? {
        Notice::Disabled | Notice::Enabled if notices != Notices::Administrator => None,
        notice => Some(notice),
    }
}

/// What is wrong with a share or unshare form: the sentence the page shows
/// (escaped where it is printed, as the field's name is the person's text).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum FormProblem {
    #[error("The change did not come as the form of this page.")]
    NotAForm,
    #[error("The form is larger than 4 KiB.")]
    TooLarge,
    #[error("The form gives the field \u{201c}{name}\u{201d} twice.")]
    Twice { name: String },
    #[error("The form has a % that is not an escape.")]
    BrokenEscape,
    #[error("The form is not written as this page's form is.")]
    Unwritten,
    #[error("The form asks for neither sharing nor unsharing.")]
    NeitherAction,
    #[error("The form does not say whether to share or to unshare.")]
    NoAction,
    #[error(
        "The form does not say whom to share with: a person by email or user id, a Group, or everyone."
    )]
    NoKind,
    #[error(
        "The form names no kind of entry it takes: a person by email or user id, a Group, or everyone."
    )]
    UnknownKind,
    #[error("The form gives no {what}.")]
    NoValue { what: &'static str },
    #[error("The {what} must be 1 to {MAX_ENTRY_BYTES} bytes, without control characters.")]
    ValueBounds { what: &'static str },
}

impl FormProblem {
    /// What the reader of fields said, as the page's sentence.
    fn of(error: &FormError) -> Self {
        match error {
            FormError::Twice(name) => Self::Twice {
                name: (*name).to_owned(),
            },
            FormError::BrokenEscape => Self::BrokenEscape,
            FormError::Missing(_) | FormError::Wrong => Self::Unwritten,
        }
    }
}

/// The share and unshare forms as the body holds them: `action`, `kind` and
/// `value`, each at most once (the reader refuses one given twice); other
/// fields are not looked at.
#[derive(serde::Deserialize)]
struct ShareFields {
    action: Option<String>,
    kind: Option<String>,
    value: Option<String>,
}

words! {
    /// What the sharing form's `action` says.
    ShareAction {
        Share => "share",
        Unshare => "unshare",
    }
}

/// The share and unshare forms: `action`, `kind` and `value` (surrounding
/// white space dropped; not looked at for `everyone`). The words say what was
/// wrong.
fn share_form(fields: ShareFields) -> Result<ShareForm, FormProblem> {
    let ShareFields {
        action,
        kind,
        value,
    } = fields;
    let share = match action.as_deref().map(ShareAction::of) {
        Some(Some(ShareAction::Share)) => true,
        Some(Some(ShareAction::Unshare)) => false,
        Some(None) => return Err(FormProblem::NeitherAction),
        None => return Err(FormProblem::NoAction),
    };
    let Some(kind) = kind else {
        return Err(FormProblem::NoKind);
    };
    let kind = ShareKind::of(&kind);
    if kind == Some(ShareKind::Everyone) {
        return Ok(ShareForm {
            share,
            asked: Asked::Entry(Named::Everyone),
        });
    }
    let what = match kind {
        Some(ShareKind::Email) => "email address",
        Some(ShareKind::User) => "user id",
        Some(ShareKind::Group) => "Group",
        Some(ShareKind::PlatformGroup) => "Group of the platform",
        Some(ShareKind::Everyone) | None => {
            return Err(FormProblem::UnknownKind);
        }
    };
    let Some(value) = value else {
        return Err(FormProblem::NoValue { what });
    };
    let value = value.trim();
    if !crate::resources::fits_text(value, MAX_ENTRY_BYTES) {
        return Err(FormProblem::ValueBounds { what });
    }
    // Owned: the change is handed to the registry; once a change. The text
    // passed `fits_text`, the rule of a User id and of a Group alike, so the
    // refusal below is the one that check makes.
    let asked = match kind {
        Some(ShareKind::Email) => Asked::Email(value.to_owned()),
        Some(ShareKind::User) => Asked::Entry(Named::User(
            UserId::new(value).map_err(|_| FormProblem::ValueBounds { what })?,
        )),
        Some(ShareKind::PlatformGroup) => Asked::Entry(Named::PlatformGroup(
            Group::new(value).map_err(|_| FormProblem::ValueBounds { what })?,
        )),
        _ => Asked::Entry(Named::Group(
            Group::new(value).map_err(|_| FormProblem::ValueBounds { what })?,
        )),
    };
    Ok(ShareForm { share, asked })
}

#[cfg(test)]
mod form_tests {
    use super::*;
    use crate::page_input::read_pairs;

    /// A body read as the route reads one: its fields, then the form.
    fn read_form(body: &[u8]) -> Result<ShareForm, FormProblem> {
        let text = std::str::from_utf8(body).map_err(|_| FormProblem::BrokenEscape)?;
        let fields = read_pairs::<ShareFields>(text).map_err(|e| FormProblem::of(&e))?;
        share_form(fields)
    }

    // The sentences are the literals of the code before `FormProblem`
    // existed.
    #[test]
    fn each_sentence_of_the_form_reader_is_the_old_one() {
        let says = |body: &str| {
            read_form(body.as_bytes())
                .err()
                .map(|problem| problem.to_string())
        };
        let cases = [
            (
                "action=share&action=share",
                "The form gives the field \u{201c}action\u{201d} twice.",
            ),
            (
                "kind=email&kind=user",
                "The form gives the field \u{201c}kind\u{201d} twice.",
            ),
            (
                "value=a&value=b",
                "The form gives the field \u{201c}value\u{201d} twice.",
            ),
            (
                "action=other",
                "The form asks for neither sharing nor unsharing.",
            ),
            (
                "kind=email",
                "The form does not say whether to share or to unshare.",
            ),
            (
                "action=share",
                "The form does not say whom to share with: a person by email or user id, a Group, or everyone.",
            ),
            (
                "action=share&kind=other",
                "The form names no kind of entry it takes: a person by email or user id, a Group, or everyone.",
            ),
            (
                "action=share&kind=email",
                "The form gives no email address.",
            ),
            ("action=share&kind=user", "The form gives no user id."),
            ("action=share&kind=group", "The form gives no Group."),
            (
                "action=share&kind=email&value=",
                "The email address must be 1 to 256 bytes, without control characters.",
            ),
            (
                "action=unshare&kind=group&value=%07",
                "The Group must be 1 to 256 bytes, without control characters.",
            ),
        ];
        for (body, sentence) in cases {
            assert_eq!(says(body).as_deref(), Some(sentence), "{body}");
        }
        assert!(read_form(b"action=share&kind=everyone").is_ok());
        assert_eq!(
            FormProblem::NotAForm.to_string(),
            "The change did not come as the form of this page."
        );
        assert_eq!(
            FormProblem::TooLarge.to_string(),
            "The form is larger than 4 KiB."
        );
    }
}

/// What a page shows of a [`Reach`](crate::platform_groups::Reach): whether
/// it is so, or an error when memory does not know (the page's `503`).
fn known(reach: crate::platform_groups::Reach) -> Result<bool, GroupsNotKnown> {
    match reach {
        crate::platform_groups::Reach::In => Ok(true),
        crate::platform_groups::Reach::Out => Ok(false),
        crate::platform_groups::Reach::Unknown => Err(GroupsNotKnown),
    }
}

/// The members of a Group of the platform an entry names are not known now.
#[derive(Debug, thiserror::Error)]
#[error("the members of a Group of the platform are not known now")]
struct GroupsNotKnown;
