//! The Dashboard's pages: HTML of the platform's own, with the headers
//! every page of the platform's own carries (`theme::own_headers`:
//! `no-store`, `nosniff`, `same-origin`, and a policy with
//! `default-src 'none'`, `frame-ancestors 'none'` and `form-action
//! 'self'`), the one theme of the platform's pages (crate::theme), no
//! script, no outside resource.
//! Every page is built by `maud::html!`, which escapes everything that is
//! interpolated, in text and in attributes alike (ADR 0034, rule 26).
//!
//! The `data-vm-...` attributes are what the contract names for a test (and
//! a Coding agent) to read; the page says the same for a person, by the
//! product owner's four rules (`.claude/skills/ui-ux/SKILL.md`): each thing
//! once, a mark and a colour before words (a state's mark always with its
//! words beside it or hidden for a reader who hears the page, never colour
//! alone), the list holding only what is needed to choose and open an
//! Application and its own page the rest.
//!
//! **Size.** Bounded by what a page shows: at most 100 Applications, each
//! a name, a description and its address (one Application's page: at most
//! 100 Contributors, and at most 1,000 entries of whom it is shared with,
//! each with its unshare form), each an id or Group of at most 256 bytes
//! and a name and email of at most 256 each, at most six times longer once
//! escaped (`&quot;`); and the Resources each serving Version declares.
//! So about 10 MiB at worst for the Application's page, plus the declared
//! Resources, and less for the list; measured before the list lost its
//! Contributors, with ids of 15 bytes: 222 KiB for 100 Applications of 30
//! Contributors, 401 KiB for one shared with 1,000
//! (/tmp/t44-bench/result.json).

use std::collections::BTreeMap;

use crate::registry::ApplicationName;

use authz::AccessLevel;
use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{ALLOW, CONTENT_TYPE, HeaderValue, LOCATION};
use hyper::{Response, StatusCode};
use maud::{Markup, html};

use super::Seen;
use super::path::{DashboardPath, DashboardPattern};
use crate::calendar::{Civil, Timestamp};
use crate::registry::{Declaration, Declared, MAX_SHARED_WITH, Named};
use crate::theme::{self, Icon, Layout, Mark, NoticeAttrs, Place, Role, own_headers, retry_after};
use crate::user::{GroupsNotice, User};

type Answer = Response<Full<Bytes>>;

/// Whom a page is for: the User, their name when the platform knows it,
/// and the sign-in address's sign-out with OIDC.
pub(crate) struct Viewer<'a> {
    pub user: &'a User,
    pub name: Option<String>,
    pub sign_out: Option<String>,
    /// Whether the person is a Platform administrator, as decided at this
    /// request: their header holds the way in to the pages under `/admin`.
    pub admin: Option<&'a crate::administrators::Approval>,
}

impl Viewer<'_> {
    /// Whether the platform keeps a record of people here: with OIDC (whose
    /// pages link the sign-out); the stand-in keeps none.
    pub fn records_people(&self) -> Records {
        if self.sign_out.is_some() {
            Records::Kept
        } else {
            Records::NotKept
        }
    }
}

/// Whether the platform keeps a record of people here ([`Viewer::records_people`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Records {
    /// With OIDC.
    Kept,
    /// The stand-in keeps none.
    NotKept,
}

/// Whether a list has a page after the one shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// There is one.
    Page,
    /// This is the last.
    End,
}

/// What a person is: `user`, `group` or `everyone`, and the id or the Group.
pub(crate) struct PersonKind<'a> {
    pub kind: &'static str,
    pub id: Option<&'a str>,
}

/// A person, a Group or everyone, as a page shows them.
pub(crate) struct Person<'a> {
    named: &'a Named,
    /// A person's name, or a directory Group's.
    name: Option<&'a str>,
    email: Option<&'a str>,
    /// A person the platform has never seen: it keeps a record of people
    /// (OIDC) and knows neither a name nor an email of them.
    unseen: bool,
}

impl<'a> Person<'a> {
    /// `records`: whether the platform keeps a record of people here.
    pub fn of(
        named: &'a Named,
        name: Option<&'a str>,
        email: Option<&'a str>,
        records: Records,
    ) -> Self {
        let unseen = records == Records::Kept
            && matches!(named, Named::User(_) | Named::OddUser(_))
            && name.is_none()
            && email.is_none();
        Self {
            named,
            name,
            email,
            unseen,
        }
    }

    /// Whether the person's element carries `data-vm-unseen`: one never
    /// seen.
    pub(super) fn is_unseen(&self) -> bool {
        self.unseen
    }

    /// Whether the person's element carries `data-vm-pending`: an address
    /// nobody has signed in with yet (one stored that is no address has no
    /// effect, and is not pending).
    pub(super) fn is_pending(&self) -> bool {
        matches!(self.named, Named::Pending(_))
    }

    /// `user`, `group` or `everyone`, and the id or the Group.
    pub(super) fn kind(&self) -> PersonKind<'a> {
        match self.named {
            Named::User(id) => PersonKind {
                kind: "user",
                id: Some(id.as_str()),
            },
            Named::Group(group) => PersonKind {
                kind: "group",
                id: Some(group.as_str()),
            },
            Named::Everyone => PersonKind {
                kind: "everyone",
                id: None,
            },
            Named::OddUser(id) => PersonKind {
                kind: "user",
                id: Some(id.as_str()),
            },
            Named::OddGroup(group) => PersonKind {
                kind: "group",
                id: Some(group.as_str()),
            },
            Named::PlatformGroup(group) => PersonKind {
                kind: crate::who::EntryKind::PlatformGroup.word(),
                id: Some(group.as_str()),
            },
            Named::OddPlatformGroup(group) => PersonKind {
                kind: crate::who::EntryKind::PlatformGroup.word(),
                id: Some(group.as_str()),
            },
            // An address nobody has signed in with, kept pending.
            Named::Pending(_) | Named::OddPending(_) => PersonKind {
                kind: crate::who::EntryKind::Email.word(),
                id: Some(self.named.stored_name()),
            },
        }
    }

    /// A person as a row shows them: the mark of their kind (a person, a
    /// Group, everyone), then what is known of them, the name first and
    /// loudest, the email and the id small beneath it; for one the
    /// platform has never seen, a mark and words saying so and to check
    /// the id, as the tool says it (crate::tool::sharing's `entry_words`).
    pub(super) fn row(&self) -> Markup {
        match self.named {
            Named::User(id) => html! {
                (theme::icon(Icon::Person, "A person:"))
                span.lines {
                    @match (self.name, self.email) {
                        (Some(name), email) => {
                            span.name { (name) }
                            span.more {
                                @if let Some(email) = email { (email) }
                                code.id { (id) }
                            }
                        }
                        (None, Some(email)) => {
                            span.name { (email) }
                            span.more { code.id { (id) } }
                        }
                        (None, None) => {
                            span.name { code.id.as-name { (id) } }
                        }
                    }
                    @if self.unseen {
                        span.unseen {
                            (Icon::Warn.svg())
                            "not seen signing in here yet: check the id"
                        }
                    }
                }
            },
            // A directory Group: its name when the platform was told one,
            // its id beneath it (or the id alone), in the element that
            // carries the id.
            Named::Group(group) => html! {
                (theme::icon(Icon::Group, "The Group"))
                span.lines data-vm-group-id=(group) {
                    @if let Some(name) = self.name {
                        span.name { (name) }
                        span.more { code.id { (group) } }
                    } @else {
                        span.name { (group) }
                    }
                }
            },
            Named::OddUser(id) => html! {
                (theme::icon(Icon::Person, "A person:"))
                span.lines {
                    span.name { code.id.as-name { (id) } }
                    span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not a user id" }
                }
            },
            Named::OddGroup(group) => html! {
                (theme::icon(Icon::Group, "The Group"))
                span.lines {
                    span.name { (group) }
                    span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not a Group's name" }
                }
            },
            Named::PlatformGroup(group) => html! {
                (theme::icon(Icon::Group, "A Group of the platform:"))
                span.lines {
                    span.name { (group) }
                    (platform_mark())
                }
            },
            Named::OddPlatformGroup(group) => html! {
                (theme::icon(Icon::Group, "A Group of the platform:"))
                span.lines {
                    span.name { (group) }
                    (platform_mark())
                    span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not a Group's name" }
                }
            },
            Named::Everyone => html! {
                (Icon::Everyone.svg())
                span.lines { span.name { "Everyone who can sign in here" } }
            },
            Named::Pending(address) => html! {
                (theme::icon(Icon::Person, "A person:"))
                span.lines {
                    span.name { (address.as_str()) }
                    span.unseen { (Icon::Pending.svg()) "has not signed in yet" }
                }
            },
            Named::OddPending(written) => html! {
                (theme::icon(Icon::Person, "A person:"))
                span.lines {
                    span.name { (written) }
                    span.unseen data-vm-no-effect { (Icon::Warn.svg()) "has no effect: not an email address" }
                }
            },
        }
    }

    /// Whom an unshare button names, for a reader who hears it: the name,
    /// else the email, else the id; the Group; everyone.
    fn object(&self) -> String {
        match self.named {
            Named::User(id) => self.name.or(self.email).unwrap_or(id.as_str()).to_owned(),
            Named::Group(group) => format!("the Group {group}"),
            Named::Everyone => "everyone".to_owned(),
            Named::OddUser(id) => id.clone(),
            Named::OddGroup(group) => format!("the Group {group}"),
            Named::PlatformGroup(group) => format!("the Group of the platform {group}"),
            Named::OddPlatformGroup(group) => format!("the Group of the platform {group}"),
            Named::Pending(_) | Named::OddPending(_) => self.named.stored_name().to_owned(),
        }
    }
}

/// The mark of a Group of the platform beside its name, in words a screen
/// reader says too: the platform keeps it, not the company's directory.
pub(super) fn platform_mark() -> Markup {
    html! {
        span.pill data-vm-platform-group { "kept on the platform" }
    }
}

/// One Application as the list and its own page show it.
pub(crate) struct Block<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    /// `contributor`, `shared`, or `none` for a Platform administrator it
    /// is not shared with.
    pub relation: Relation,
    pub serving: Option<u64>,
    /// Its address with `/`, when a Version serves.
    pub open: Option<String>,
    /// Its address, shown on its own page.
    pub address: Option<String>,
    /// Its Contributors, shown on its own page (the list shows none).
    pub contributors: Vec<Person<'a>>,
    /// What its serving Version declares.
    pub declared: Option<&'a Declared>,
    pub seen: &'a BTreeMap<&'a str, Seen>,
    /// Since when a Platform administrator has disabled it (RFC 3339);
    /// `None` when it is not disabled. Who did is shown to a Platform
    /// administrator only ([`Block::admin`]).
    pub disabled: Option<Timestamp>,
    /// What its own page shows a Platform administrator besides; `None`
    /// for anyone else, and on the list.
    pub admin: Option<AdminSees<'a>>,
}

/// What an Application's own page shows a Platform administrator besides
/// what it shows anyone (blackbox/CONTRACT.md, "The Dashboard for Platform
/// administrators: One Application, as a Platform administrator sees it").
pub(crate) struct AdminSees<'a> {
    /// `usage.requests` and `usage.users` of `GET /v1/admin/applications`.
    pub requests: i64,
    pub users: i64,
    /// Who disabled it, when it is disabled.
    pub disabled_by: Option<&'a str>,
}

words! {
    /// What a change led to: the word is `?changed=` of the address the change
    /// redirects to and the page's `data-vm-notice`.
    Notice {
        Shared => "shared",
        Unshared => "unshared",
        Nothing => "nothing",
        /// A Platform administrator's disable, made (to them only).
        Disabled => "disabled",
        /// A Platform administrator's enable, made (to them only).
        Enabled => "enabled",
    }
}

/// Why a change of sharing was refused.
pub(crate) enum Refusal {
    NotFound,
    NotAContributor,
    Malformed(String),
    AmbiguousEmail(String),
    /// No Group of the platform has this name.
    UnknownGroup(String),
    TooMany,
    LastContributor,
    Unavailable,
    TimedOut,
}

/// A page: `title` and `main`, the content under the Dashboard's header.
/// Whatever is interpolated is escaped by `maud`.
pub(super) fn page(
    status: StatusCode,
    viewer: &Viewer<'_>,
    title: &str,
    layout: Layout,
    main: &Markup,
) -> Answer {
    let id = viewer.user.id.as_str();
    let who = html! {
        div.who {
            // The way in to the pages of Platform administrators: a shield,
            // the word beside it from 40rem up (hidden from sight, not from
            // a reader who hears it, below that).
            @if viewer.admin.is_some() {
                a.btn.quiet.compact.admin-link data-vm-admin href=(DashboardPattern::AdminApplications.word()) {
                    (Icon::Shield.svg())
                    span.word { "Administration" }
                }
            }
            p.person data-vm-user=(id) {
                span.vh { "Signed in as " }
                @match &viewer.name {
                    Some(name) => {
                        span.name { (name) }
                        " "
                        code.id { (id) }
                    }
                    None => { code.id.as-name { (id) } }
                }
            }
            @if let Some(at) = viewer.sign_out.as_deref() {
                a.btn.quiet.compact href=(at) { "Sign out" }
            }
        }
    };
    let html = theme::page(
        &format!("{title} \u{2014} Dashboard"),
        Place::Dashboard { who: &who },
        layout,
        main,
    );
    let mut response = Response::new(Full::new(Bytes::from(html.into_string())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    own_headers(headers);
    if status == StatusCode::SERVICE_UNAVAILABLE {
        retry_after(headers);
    }
    response
}

/// `GET /`: the Applications of this page, those contributed to first.
/// Each is a card that holds what is needed to choose and open it: its
/// name (the way to its own page), its description, its state, and the
/// way to open it. Everything else known of it is one step away, on its
/// own page.
pub(crate) fn list(
    viewer: &Viewer<'_>,
    blocks: &[Block<'_>],
    page_number: i64,
    more: Next,
) -> Answer {
    let (mine, shared): (Vec<&Block<'_>>, Vec<&Block<'_>>) = blocks
        .iter()
        .partition(|b| b.relation == Relation::Contributor);
    let main = html! {
        h1.page-title { "Your Applications" }
        @match viewer.user.groups_read.notice() {
            GroupsNotice::None => {}
            GroupsNotice::NotRead => {
                (theme::notice(
                    Mark::Warn,
                    NoticeAttrs {
                        groups_notice: Some(viewer.user.groups_read.word()),
                        ..NoticeAttrs::default()
                    },
                    "Your company's sign-in has Groups for you that the platform could not read, so what a Group would give you is not yours here. Ask a Platform administrator.",
                ))
            }
            GroupsNotice::Refused => {
                (theme::notice(
                    Mark::Warn,
                    NoticeAttrs {
                        groups_notice: Some(viewer.user.groups_read.word()),
                        ..NoticeAttrs::default()
                    },
                    "Your company's directory would not tell the platform your Groups, so what a Group from it would give you is not yours here. Ask a Platform administrator.",
                ))
            }
        }
        @for (heading, group) in [("You contribute to", mine), ("Shared with you", shared)] {
            @if !group.is_empty() {
                section.group {
                    h2.over { (heading) }
                    ul.apps {
                        @for block in group {
                            li { (card(block)) }
                        }
                    }
                }
            }
        }
        @if blocks.is_empty() {
            @if page_number == 1 {
                div.empty {
                    p.first { "Nothing is shared with you yet, and you contribute to no Application." }
                    p { "An Application is made with the command-line tool " code { "vibe" } ": a Coding agent runs it for you." }
                }
            } @else {
                div.empty { p.first { "There is no Application on this page." } }
            }
        }
        @if page_number > 1 || more == Next::Page {
            nav.pages aria-label="Pages" {
                @if page_number > 1 {
                    a.btn data-vm-previous href={(DashboardPattern::ROOT) "?page=" (page_number - 1)} {
                        (Icon::Back.svg())
                        "Previous page"
                    }
                }
                @if more == Next::Page {
                    a.btn.next data-vm-next href={(DashboardPattern::ROOT) "?page=" (page_number + 1)} {
                        "Next page"
                        (Icon::Forward.svg())
                    }
                }
            }
        }
    };
    page(
        StatusCode::OK,
        viewer,
        "Your Applications",
        Layout::Column,
        &main,
    )
}

/// Where an Application's element is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    /// On its own page.
    Whole,
    /// In the list.
    InList,
}

/// An Application's element, in the list and on its own page: the
/// attributes every one carries, around `content`. `since`: whether
/// `data-vm-disabled` says since when (and by whom, to a Platform
/// administrator), as on its own page, or is a flag, as on the list.
fn application_element(block: &Block<'_>, shown: Shown, content: &Markup) -> Markup {
    let whole = shown == Shown::Whole;
    let serving = block
        .serving
        .map_or_else(|| "none".to_owned(), |number| number.to_string());
    let since = block.disabled.filter(|_| whole);
    let by = block
        .admin
        .as_ref()
        .and_then(|a| a.disabled_by)
        .filter(|_| since.is_some());
    html! {
        article class={"app " (if whole { "whole" } else { "card" })}
            data-vm-application=(block.name)
            data-vm-relation=(block.relation.word())
            data-vm-serving=(serving)
            data-vm-attention=(attention(block).word())
            data-vm-disabled=[since.map(Timestamp::text)]
            data-vm-disabled[block.disabled.is_some() && !whole]
            data-vm-disabled-by=[by]
        {
            (content)
        }
    }
}

/// A time as a person reads it: `2026-11-21 16:25 UTC`.
pub(super) fn when(time: Timestamp) -> String {
    let Civil { hour, minute, .. } = time.civil();
    format!("{} {hour:02}:{minute:02} UTC", time.day())
}

/// A time to the second: `2026-11-21 16:25:07`.
pub(super) fn when_second(time: Timestamp) -> String {
    let Civil {
        hour,
        minute,
        second,
        ..
    } = time.civil();
    format!("{} {hour:02}:{minute:02}:{second:02}", time.day())
}

/// The mark of an Application a Platform administrator has disabled: a
/// lock and the word.
pub(super) fn disabled_mark() -> Markup {
    html! {
        span.pill.err data-vm-disabled-mark {
            (Icon::Lock.svg())
            "Disabled"
        }
    }
}

/// The mark of an Application no Version serves: a dashed circle and the
/// words.
pub(super) fn not_deployed() -> Markup {
    html! {
        span.pill {
            (Icon::Empty.svg())
            "Not deployed"
        }
    }
}

/// The link that opens an Application at its address: the mark of
/// opening and the word, the name for a reader who hears it.
fn open_link(open: &str, name: &str, class: &str) -> Markup {
    html! {
        a class=(class) data-vm-open href=(open) {
            (Icon::Open.svg())
            "Open"
            span.vh { " " (name) }
        }
    }
}

/// One Application as a card of the list: its name (a link to its own
/// page), its state (not deployed; a part that will refuse the person),
/// its description, and the way to open it.
fn card(block: &Block<'_>) -> Markup {
    let content = html! {
        div.text {
            div.app-head {
                h3 { a.name data-vm-details href=(DashboardPath::Application(block.name)) { (block.name) } }
                @if block.disabled.is_some() {
                    (disabled_mark())
                } @else if block.serving.is_none() {
                    (not_deployed())
                } @else if let Some(mark) = attention(block).mark() {
                    (mark)
                }
            }
            @if let Some(description) = block.description {
                p.desc data-vm-description { (description) }
            }
        }
        @if let (Some(open), Some(_), None) = (&block.open, block.serving, block.disabled) {
            (open_link(open, block.name, "btn"))
        }
    };
    application_element(block, Shown::InList, &content)
}

words! {
    /// The worst standing among the Resources the serving Version declares:
    /// one computation for both `data-vm-attention` and the list's mark, so
    /// the two cannot disagree; its word is what `data-vm-attention` says.
    #[derive(PartialOrd, Ord)]
    Attention {
        None => "none",
        Unknown => "unknown",
        NotRegistered => "not-registered",
        MissingAccess => "missing-access",
    }
}

impl Attention {
    /// The mark a card of the list carries when a part of the Application
    /// will not work for the person (whom to ask, and which part, are on
    /// its own page); none for [`Attention::None`].
    fn mark(self) -> Option<Markup> {
        let (class, icon, words) = match self {
            Self::MissingAccess => ("err", Icon::Cross, "Missing access"),
            Self::NotRegistered => ("warn", Icon::Warn, "Not set up"),
            Self::Unknown => ("", Icon::Pending, "Access unknown"),
            Self::None => return None,
        };
        Some(html! {
            span class={"pill " (class)} {
                (icon.svg())
                (words)
            }
        })
    }
}

words! {
    /// How a person stands to an Application (`data-vm-relation`).
    Relation {
        /// A Contributor.
        Contributor => "contributor",
        /// It is shared with them.
        Shared => "shared",
        /// A Platform administrator it is not shared with.
        None => "none",
    }
}

words! {
    /// How what a person holds of a Resource stands against what the
    /// Application declares of it (`data-vm-standing`).
    Holding {
        /// They hold what is declared, or more.
        Enough => "enough",
        /// They hold less than is declared.
        Lower => "lower",
        /// They hold nothing.
        None => "none",
        /// No Resource of that name is registered.
        NotRegistered => "not-registered",
        /// It cannot be told now.
        Unknown => "unknown",
    }
}

/// The worst standing of the Application's declared Resources for the
/// person; [`Attention::None`] with no Resource declared or no Version
/// serving.
fn attention(block: &Block<'_>) -> Attention {
    let Some(declared) = block.declared.filter(|_| block.serving.is_some()) else {
        return Attention::None;
    };
    let mut worst = Attention::None;
    for (resource, level) in declared.iter() {
        if let Some(seen) = block.seen.get(resource.as_str()) {
            let this = match standing(level.level, seen).1 {
                Holding::Lower | Holding::None => Attention::MissingAccess,
                Holding::NotRegistered => Attention::NotRegistered,
                Holding::Unknown => Attention::Unknown,
                Holding::Enough => Attention::None,
            };
            worst = worst.max(this);
        }
    }
    worst
}

/// What the User holds of a Resource declared at `declared`, as
/// `data-vm-yours` says it, and their standing (`data-vm-standing`).
fn standing(declared: AccessLevel, seen: &Seen) -> (&'static str, Holding) {
    match seen {
        Seen::Missing => ("none", Holding::NotRegistered),
        Seen::Unknown => ("unknown", Holding::Unknown),
        Seen::Known(read) => match read.level {
            None => ("none", Holding::None),
            Some(held) if held >= declared => (held.word(), Holding::Enough),
            Some(held) => (held.word(), Holding::Lower),
        },
    }
}

/// One Application on its own page: its name and Version, its
/// description, the way to open it beside its address, who can open it,
/// and the Resources it uses.
fn whole(block: &Block<'_>, people: &Markup, notice: Option<Notice>) -> Markup {
    let disabled_by = block.admin.as_ref().and_then(|a| a.disabled_by);
    let content = html! {
        div.app-head {
            h1 { (block.name) }
            @match block.serving {
                Some(number) => {
                    span.pill.ver {
                        span aria-hidden="true" { "v" (number) }
                        span.vh { "Version " (number) }
                    }
                }
                None => { (not_deployed()) }
            }
        }
        @if let Some(description) = block.description {
            p.desc data-vm-description { (description) }
        }
        @if let Some(since) = block.disabled {
            @let at = html! { time datetime=(since.text()) { (when(since)) } };
            @match (disabled_by, notice) {
                // A Platform administrator who has just disabled it: the
                // notice of the change says when and by whom, once.
                (Some(by), Some(Notice::Disabled)) => {
                    (theme::notice(
                        Mark::Ok,
                        NoticeAttrs {
                            role: Some(Role::Status),
                            notice: Some(Notice::Disabled.word()),
                            ..NoticeAttrs::default()
                        },
                        html! {
                            "Disabled on " (at) " by " code.id { (by) }
                            ": its address answers every request that it is disabled."
                        },
                    ))
                }
                (Some(by), _) => {
                    (theme::notice(
                        Mark::Warn,
                        NoticeAttrs {
                            disabled_notice: true,
                            ..NoticeAttrs::default()
                        },
                        html! {
                            "Disabled on " (at) " by " code.id { (by) }
                            ": its address answers every request that it is disabled."
                        },
                    ))
                }
                (None, _) => {
                    (theme::notice(
                        Mark::Warn,
                        NoticeAttrs {
                            disabled_notice: true,
                            ..NoticeAttrs::default()
                        },
                        html! {
                            "A Platform administrator disabled this Application on " (at)
                            ". Only a Platform administrator enables it again: ask your company's IT."
                        },
                    ))
                }
            }
        }
        div.actions {
            @if let (Some(open), Some(_), None) = (&block.open, block.serving, block.disabled) {
                (open_link(open, block.name, "btn"))
            }
            @if block.relation == Relation::None {
                p.lockline {
                    (Icon::Lock.svg())
                    span { "Not shared with you, so you cannot open it: you read this page as a Platform administrator." }
                }
            }
            @if let Some(address) = &block.address {
                code.id.address { (address) }
            }
        }
        @if let Some(admin) = &block.admin {
            (admin_strip(block, admin))
        }
        @if block.serving.is_some()
            && let Some(declared) = block.declared
            && !declared.resources.is_empty()
        {
            section.section {
                h2 { "Resources it uses" }
                table.res {
                    thead {
                        tr {
                            th scope="col" { "Resource" }
                            th scope="col" { "Needs" }
                            th scope="col" { "You hold" }
                        }
                    }
                    tbody {
                        @for (resource, level) in declared.iter() {
                            @if let Some(seen) = block.seen.get(resource.as_str()) {
                                (resource_row(resource, level, seen))
                            }
                        }
                    }
                }
            }
        }
        (people)
    };
    application_element(block, Shown::Whole, &content)
}

/// What a Platform administrator has on an Application's own page: its
/// usage, the way to its Operation log, and the way to disable it (a link
/// to the page that confirms it) or the button that enables it.
fn admin_strip(block: &Block<'_>, admin: &AdminSees<'_>) -> Markup {
    let query = theme::query_value(block.name);
    html! {
        div.admin-strip {
            p.usage-line data-vm-usage data-vm-requests=(admin.requests) data-vm-users=(admin.users) {
                (Icon::Activity.svg())
                span.num { (thousands(admin.requests)) }
                " " (if admin.requests == 1 { "request" } else { "requests" }) " by "
                (Icon::Person.svg())
                span.num { (thousands(admin.users)) }
                " " (if admin.users == 1 { "User" } else { "Users" }) " in the last 30 days"
            }
            div.actions {
                a.btn.quiet.compact data-vm-operation-log href={(DashboardPattern::OperationLog.word()) "?application=" (query)} {
                    (Icon::Log.svg())
                    "Operation log"
                }
                @if block.disabled.is_some() {
                    form data-vm-form="enable" method="post" action=(DashboardPath::Enable(block.name)) {
                        button type="submit" class="primary" {
                            (Icon::Play.svg())
                            "Enable " (block.name)
                        }
                    }
                } @else {
                    a.btn.quiet.danger data-vm-disable href=(DashboardPath::Disable(block.name)) {
                        (Icon::Stop.svg())
                        "Disable"
                        span.vh { " " (block.name) }
                    }
                }
            }
        }
    }
}

/// One declared Resource and the User's standing with it: a mark in the
/// standing's colour (its name hidden beside it for a reader who hears
/// it), its kind, what it needs, what they hold, and whom to ask where they
/// hold too little.
fn resource_row(name: &str, declaration: &Declaration, seen: &Seen) -> Markup {
    let declared = declaration.level;
    let declared_name = declared.word();
    let (yours, standing) = standing(declared, seen);
    let ask = match (seen, standing) {
        (Seen::Known(read), Holding::Lower | Holding::None) => {
            Some(read.resource.contact().to_string())
        }
        _ => None,
    };
    let (icon, said, held) = match standing {
        Holding::Enough => (Icon::Check, "Enough:", yours),
        Holding::Lower => (
            Icon::Warn,
            "Too low, so what needs more is refused for you:",
            yours,
        ),
        Holding::None => (
            Icon::Cross,
            "No access, so this part is refused for you:",
            "nothing",
        ),
        Holding::NotRegistered => (Icon::Unknown, "Works for nobody yet:", "not registered"),
        Holding::Unknown => (Icon::Pending, "Cannot tell:", "cannot tell now"),
    };
    html! {
        tr class=(standing.word())
            data-vm-resource=(name)
            data-vm-kind=(declaration.kind.word())
            data-vm-declared=(declared_name)
            data-vm-yours=(yours)
            data-vm-standing=(standing.word())
            data-vm-ask=[ask.as_deref()]
        {
            td {
                div.it {
                    (theme::icon(icon, said))
                    div {
                        code { (name) }
                        @if let Some(ask) = &ask {
                            p.ask { "Ask " (ask) "." }
                        }
                    }
                }
            }
            td.lv data-label="needs" { (declared_name) }
            td.lv data-label="you hold" { (held) }
        }
    }
}

/// `GET /applications/<name>`: the Application; whom it is shared with
/// (`shared`) to a Contributor and a Platform administrator; the forms to
/// a Contributor.
pub(crate) fn application(
    viewer: &Viewer<'_>,
    block: &Block<'_>,
    shared: Option<&[Person<'_>]>,
    notice: Option<Notice>,
) -> Answer {
    // `relation` is `contributor` for a Contributor, whom the forms are for.
    let contributor = block.relation == Relation::Contributor;
    let action = DashboardPath::Sharing(block.name).to_string();
    // The notice of a disable is said where the disable is, in the
    // Application, when it is disabled and its Platform administrator sees
    // by whom ([`whole`]).
    let said_inside = matches!(notice, Some(Notice::Disabled))
        && block.disabled.is_some()
        && block
            .admin
            .as_ref()
            .is_some_and(|a| a.disabled_by.is_some());
    let people = html! {
        section.section {
            h2 { "Who can open it" }
            div.sub {
                h3.over { "Contributors" }
                @if contributor {
                    p.small.soft { "Changed with the command-line tool " code { "vibe" } }
                }
            }
            ul.rows {
                @for person in &block.contributors {
                    @let PersonKind { kind, id } = person.kind();
                    li data-vm-contributor=(kind) data-vm-id=(id.unwrap_or_default()) data-vm-unseen[person.is_unseen()] data-vm-pending[person.is_pending()] {
                        span.who-is { (person.row()) }
                    }
                }
            }
            @match shared {
                None => {
                    p.lockline.after {
                        (Icon::Lock.svg())
                        span { "Only its Contributors see whom else it is shared with." }
                    }
                }
                Some([]) => {
                    p.soft.after { "Only its Contributors can open it." }
                }
                Some(entries) => {
                    div.sub { h3.over { "Shared with" } }
                    ul.rows {
                        @for person in entries {
                            @let PersonKind { kind, id } = person.kind();
                            li data-vm-shared=(kind) data-vm-id=[id] data-vm-unseen[person.is_unseen()] data-vm-pending[person.is_pending()] {
                                span.who-is { (person.row()) }
                                @if contributor {
                                    form data-vm-form="unshare" method="post" action=(action) {
                                        input type="hidden" name="action" value="unshare";
                                        input type="hidden" name="kind" value=(kind);
                                        input type="hidden" name="value" value=(id.unwrap_or_default());
                                        button type="submit" class="quiet danger" {
                                            "Unshare"
                                            span.vh { " " (person.object()) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if !contributor && shared.is_some() {
                p.lockline.after {
                    (Icon::Lock.svg())
                    span { "Only its Contributors change whom it is shared with." }
                }
            }
            @if contributor {
                form.share.card data-vm-form="share" method="post" action=(action) aria-label={"Share " (block.name)} {
                    input type="hidden" name="action" value="share";
                    div.field {
                        label for="kind" { "Share with" }
                        div.control {
                            select id="kind" name="kind" {
                                option value="email" { "a person, by email address" }
                                option value="user" { "a person, by user id" }
                                option value="group" { "a Group from the directory" }
                                option value="platform-group" { "a Group of the platform" }
                                option value="everyone" { "everyone who can sign in" }
                            }
                            (theme::chevron())
                        }
                    }
                    div.field {
                        label for="value" { "Email address, user id or Group" }
                        p.help id="value-help" { "Empty for everyone." }
                        div.control {
                            input id="value" type="text" name="value" autocomplete="off" spellcheck="false" aria-describedby="value-help";
                        }
                    }
                    div.form-actions {
                        button type="submit" class="primary" {
                            "Share"
                            span.vh { " " (block.name) }
                        }
                    }
                }
            }
        }
    };
    let main = html! {
        nav.crumbs aria-label="Back" {
            a.btn.quiet.compact.back href=(DashboardPattern::ROOT) {
                (Icon::Back.svg())
                "Your Applications"
            }
        }
        @if let Some(notice) = notice.filter(|_| !said_inside) {
            (notice_of_change(notice))
        }
        (whole(block, &people, notice))
    };
    page(StatusCode::OK, viewer, block.name, Layout::Column, &main)
}

/// What a change led to, said once above the Application.
fn notice_of_change(notice: Notice) -> Markup {
    let (mark, words) = match notice {
        Notice::Shared => (Mark::Ok, "Shared: they can open it now."),
        Notice::Unshared => (
            Mark::Ok,
            "Unshared: whoever it was shared with that way can no longer open it.",
        ),
        Notice::Nothing => (Mark::Info, "Nothing changed: it was so already."),
        Notice::Disabled => (
            Mark::Ok,
            "Disabled: its address answers every request that it is disabled.",
        ),
        Notice::Enabled => (Mark::Ok, "Enabled: its address serves every request again."),
    };
    theme::notice(
        mark,
        NoticeAttrs {
            role: Some(Role::Status),
            notice: Some(notice.word()),
            ..NoticeAttrs::default()
        },
        words,
    )
}

/// `303` to `location`, on the Dashboard.
pub(crate) fn see_other(location: &str) -> Answer {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::SEE_OTHER;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    own_headers(headers);
    match HeaderValue::from_str(location) {
        Ok(value) => {
            headers.insert(LOCATION, value);
        }
        Err(_) => *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR,
    }
    response
}

/// A change of sharing refused: the API's status and reason, the words for
/// a person, and the way back to the Application's page.
pub(crate) fn refused(viewer: &Viewer<'_>, application: &str, refusal: &Refusal) -> Answer {
    let (status, reason, words) = match refusal {
        Refusal::NotFound => (
            StatusCode::NOT_FOUND,
            "not-found",
            html! { "There is no Application named " code { (application) } "." },
        ),
        Refusal::NotAContributor => (
            StatusCode::FORBIDDEN,
            "not-a-contributor",
            html! { "Only the Application's Contributors change whom it is shared with, and you are not one of them: ask one of them." },
        ),
        Refusal::Malformed(problem) => (
            StatusCode::BAD_REQUEST,
            "malformed",
            html! { (problem) " Fill in the form again." },
        ),
        Refusal::AmbiguousEmail(email) => (
            StatusCode::CONFLICT,
            "ambiguous-email",
            html! {
                "More than one person who signed in here has the email address " code { (email) }
                ". Share with the user id of the one you mean instead."
            },
        ),
        Refusal::UnknownGroup(group) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown-group",
            html! {
                "No Group of the platform is named " code { (group) }
                ": Platform administrators make them"
                @if viewer.admin.is_some() {
                    " on " a href=(DashboardPattern::AdminGroups.word()) { "the Groups page" }
                }
                ". A Group from the company's directory is chosen as \"A Group from the directory\"."
            },
        ),
        Refusal::TooMany => (
            StatusCode::CONFLICT,
            "too-many",
            html! {
                "It is shared with " (thousands(MAX_SHARED_WITH))
                " entries already, the most it can be. Unshare some first, or share with a Group in place of many people."
            },
        ),
        Refusal::LastContributor => (
            StatusCode::CONFLICT,
            "last-contributor",
            html! { "That would leave the Application with no Contributor." },
        ),
        Refusal::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            html! { "The platform could not make this change just now, and cannot tell yet whether it was made. Look at the Application's page again shortly before trying again." },
        ),
        Refusal::TimedOut => (
            StatusCode::REQUEST_TIMEOUT,
            "timed-out",
            html! { "The form did not arrive in time: send it again." },
        ),
    };
    let main = html! {
        (theme::state_title(Mark::Error, Icon::Cross, "Not changed"))
        // An unknown Group of the platform is what was typed in the form's
        // field of whom, so the words are that field's error too.
        p.said data-vm-error=(reason)
            data-vm-field-error=[matches!(refusal, Refusal::UnknownGroup(_)).then_some("who")]
            role="alert" { (words) }
        div.actions {
            a.btn.primary data-vm-back href=(DashboardPath::Application(application)) {
                (Icon::Back.svg())
                span.vh { "Back to " }
                (application)
            }
        }
    };
    page(status, viewer, "Not changed", Layout::Card, &main)
}

/// The way back from a page that says one thing: the list.
fn back() -> Markup {
    html! {
        div.actions {
            a.btn.primary href=(DashboardPattern::ROOT) {
                (Icon::Back.svg())
                "Your Applications"
            }
        }
    }
}

/// `1,000`.
pub(super) fn thousands(n: i64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, c) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `403`: the Application is not shared with the person. Names no
/// Contributor and nothing else of it.
pub(crate) fn not_shared(viewer: &Viewer<'_>, application: &ApplicationName) -> Answer {
    page(
        StatusCode::FORBIDDEN,
        viewer,
        "Not shared with you",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Lock, "Not shared with you"))
            p { "To open " code { (application) } " or see it here, ask one of its Contributors to share it with you." }
            (back())
        },
    )
}

/// `404`: no Application of that name.
pub(crate) fn no_application(viewer: &Viewer<'_>, application: &str) -> Answer {
    page(
        StatusCode::NOT_FOUND,
        viewer,
        "No such Application",
        Layout::Card,
        &html! {
            (theme::state_title(
                Mark::Info,
                Icon::Unknown,
                html! { "No Application named " code { (application) } },
            ))
            (back())
        },
    )
}

/// `404` of a path the Dashboard has not.
pub(crate) fn not_found(viewer: &Viewer<'_>) -> Answer {
    page(
        StatusCode::NOT_FOUND,
        viewer,
        "No such page",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Unknown, "No such page"))
            (back())
        },
    )
}

/// `405`, with `allow`.
pub(crate) fn method_not_allowed(viewer: &Viewer<'_>, allow: HeaderValue) -> Answer {
    let mut response = page(
        StatusCode::METHOD_NOT_ALLOWED,
        viewer,
        "Method not allowed",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Unknown, "Method not allowed"))
            (back())
        },
    );
    response.headers_mut().insert(ALLOW, allow);
    response
}

/// `400`: a `page` that is not a whole number from 1 to 10000.
pub(crate) fn bad_page(viewer: &Viewer<'_>) -> Answer {
    page(
        StatusCode::BAD_REQUEST,
        viewer,
        "No such page",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Info, Icon::Unknown, "No such page"))
            p { "The pages of the list are numbered from 1 to 10000." }
            div.actions {
                a.btn.primary href=(DashboardPattern::ROOT) {
                    (Icon::Back.svg())
                    "The first page"
                }
            }
        },
    )
}

/// `503`: the platform database cannot be reached.
pub(crate) fn unavailable(viewer: &Viewer<'_>) -> Answer {
    page(
        StatusCode::SERVICE_UNAVAILABLE,
        viewer,
        "Try again shortly",
        Layout::Card,
        &html! {
            (theme::state_title(Mark::Warn, Icon::Later, "Try again shortly"))
            p { "The Dashboard cannot be shown just now." }
        },
    )
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    const ODD: &str = "a b/\"<c";

    fn block<'a>(seen: &'a BTreeMap<&'a str, Seen>, disabled: bool) -> Block<'a> {
        Block {
            name: ODD,
            description: None,
            relation: Relation::Contributor,
            serving: None,
            open: None,
            address: None,
            contributors: Vec::new(),
            declared: None,
            seen,
            disabled: disabled.then_some(Timestamp::test("2026-01-01T00:00:00Z")),
            admin: Some(AdminSees {
                requests: 1,
                users: 1,
                disabled_by: Some("ada"),
            }),
        }
    }

    fn viewer<'a>(user: &'a User, approval: &'a crate::administrators::Approval) -> Viewer<'a> {
        Viewer {
            user,
            name: None,
            sign_out: None,
            admin: Some(approval),
        }
    }

    async fn html_of(answer: Answer) -> String {
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec()).unwrap()
    }

    fn assert_safe(html: &str) {
        assert!(html.contains("a b/&quot;&lt;c"), "{html}");
        assert!(!html.contains(ODD), "{html}");
        assert!(!html.contains("\"<c"), "{html}");
    }

    fn user() -> User {
        User::new("ada".into(), vec![])
    }

    #[test]
    fn the_card_links_to_the_encoded_name() {
        let seen = BTreeMap::new();
        let out = card(&block(&seen, false)).into_string();
        assert!(
            out.contains("href=\"/applications/a%20b%2F%22%3Cc\""),
            "{out}"
        );
        assert_safe(&out);
    }

    #[test]
    fn the_admin_strip_encodes_the_name_in_path_and_query() {
        let seen = BTreeMap::new();
        for disabled in [false, true] {
            let block = block(&seen, disabled);
            let Some(admin) = block.admin.as_ref() else {
                panic!("the block has an admin part");
            };
            let out = admin_strip(&block, admin).into_string();
            assert!(
                out.contains("operation-log?application=a+b%2F%22%3Cc\""),
                "{out}"
            );
            let path = if disabled { "enable" } else { "disable" };
            assert!(
                out.contains(&format!("/admin/applications/a%20b%2F%22%3Cc/{path}")),
                "{out}"
            );
            assert_safe(&out);
        }
    }

    #[tokio::test]
    async fn the_sharing_action_encodes_the_name() {
        let seen = BTreeMap::new();
        let user = user();
        let answer = application(
            &viewer(&user, &crate::administrators::Approval::scripted(&user)),
            &block(&seen, false),
            Some(&[]),
            None,
        );
        let html = html_of(answer).await;
        assert!(
            html.contains("action=\"/applications/a%20b%2F%22%3Cc/sharing\""),
            "{html}"
        );
        assert_safe(&html);
    }

    #[tokio::test]
    async fn a_refused_change_links_back_to_the_encoded_name() {
        let user = user();
        let html = html_of(refused(
            &viewer(&user, &crate::administrators::Approval::scripted(&user)),
            ODD,
            &Refusal::NotFound,
        ))
        .await;
        assert!(
            html.contains("href=\"/applications/a%20b%2F%22%3Cc\""),
            "{html}"
        );
        assert_safe(&html);
    }
}
