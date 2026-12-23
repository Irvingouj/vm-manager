//! The Groups of the platform on the pages of Platform administrators
//! (blackbox/CONTRACT.md, "Groups of the platform: The Dashboard"): the
//! list with the form that makes one, a Group's page with its members, the
//! form that adds one and what names it, and the pages that ask before a
//! member is taken out and before a Group is removed. Each change is the
//! API's own (crate::api::groups' `create_group`, `change_members`,
//! `remove_group`), so its checks, records and bounds are not written
//! twice.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Response, StatusCode};
use maud::{Markup, html};

use super::Installed;
use super::admin_pages::{Section, added_by_words, field_error, page_title, section_page};
use super::pages::{self, Person, Viewer, when};
use super::path::{DashboardPath, DashboardPattern};
use crate::administrators::Change;
use crate::api::ApiError;
use crate::groups::{Described, DescriptionChange, GroupRead, NamedBy, Summary};
use crate::oidc::directory::SeenList;
use crate::page_input::{FormError, FormProblem as Unread, PageForm, fields_of};
use crate::platform_groups::Description;
use crate::resource_name::Group;
use crate::theme::{self, Icon, Layout, Mark, NoticeAttrs, Role};
use crate::user::UserId;
use crate::who::{Address, Asked, Entry, EntryKind, Named};

type Answer = Response<Full<Bytes>>;

/// What a description that is not taken is told.
const DESCRIPTION_WORDS: &str =
    "A description is at most 1,024 bytes, without a control character but a line end.";

/// The list of Groups of the platform.
const GROUPS_PATH: &str = DashboardPattern::AdminGroups.word();

words! {
    /// What `?changed=` on a Group's page and on the list says.
    GroupNotice {
        Created => "created",
        Described => "described",
        Added => "added",
        Removed => "removed",
        Nothing => "nothing",
    }
}

/// The query of the list and of a Group's page: the notice a change led
/// to, and on the list the Group it was about.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct GroupParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<Group>,
}

/// The fields of the form that makes a Group.
#[derive(serde::Deserialize)]
struct MakeFields {
    name: Option<String>,
    description: Option<String>,
}

/// The field of the form that describes a Group.
#[derive(serde::Deserialize)]
struct DescribeFields {
    description: Option<String>,
}

/// The fields of the form that adds a member.
#[derive(serde::Deserialize)]
struct MemberFields {
    kind: Option<String>,
    who: Option<String>,
}

/// The member a page that asks, and its form, name: exactly one of the
/// two.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct MemberParams {
    user: Option<UserId>,
    email: Option<String>,
}

impl MemberParams {
    /// The member it names, as the change takes it.
    fn asked(self) -> Option<(EntryKind, String)> {
        match (self.user, self.email) {
            (Some(id), None) => Some((EntryKind::User, id.as_str().to_owned())),
            (None, Some(email)) if Address::check(&email).is_ok() => {
                Some((EntryKind::Email, email))
            }
            _ => None,
        }
    }
}

/// What the form that makes a Group was sent with, and the errors beside
/// its fields.
#[derive(Default)]
pub(crate) struct MakeForm {
    name: String,
    description: String,
    name_error: Option<&'static str>,
    description_error: Option<&'static str>,
}

/// What the member form was sent with, and the error beside `who`.
#[derive(Default)]
pub(crate) struct MemberForm {
    kind: Option<EntryKind>,
    who: String,
    who_error: Option<&'static str>,
}

/// What the describe form was sent with, and the error beside it: shown
/// in place of the description kept when the form is shown again.
pub(crate) struct DescribeForm {
    description: String,
    error: &'static str,
}

/// What a Group's page shows in its forms: what was typed, when it is
/// shown again after a field that was not taken.
#[derive(Default)]
pub(crate) struct GroupForms {
    member: MemberForm,
    describe: Option<DescribeForm>,
}

/// A path's name, decoded once, as a Group: none when it cannot be one.
fn group_of(name: &str) -> Option<Group> {
    crate::api::group_segment(name)
}

impl Installed {
    /// `GET /admin/groups`.
    pub(super) async fn groups_page(
        &self,
        viewer: &Viewer<'_>,
        query: Result<GroupParams, FormError>,
    ) -> Answer {
        let removed = query.ok().and_then(|q| {
            (q.changed.as_deref() == Some(GroupNotice::Removed.word()))
                .then_some(q.group)
                .flatten()
        });
        self.groups_with(
            viewer,
            StatusCode::OK,
            removed.as_ref().map(Group::as_str),
            &MakeForm::default(),
        )
        .await
    }

    async fn groups_with(
        &self,
        viewer: &Viewer<'_>,
        status: StatusCode,
        removed: Option<&str>,
        form: &MakeForm,
    ) -> Answer {
        let groups = match self.api().groups().list().await {
            Ok(groups) => groups,
            Err(error) => return self.unavailable(viewer, &error),
        };
        match self.api().directory_groups(None).await {
            Ok(seen) => groups_list(
                viewer,
                status,
                &Listed {
                    groups: &groups,
                    seen: &seen,
                },
                removed,
                form,
            ),
            Err(error) => self.unavailable(viewer, &error),
        }
    }

    /// `POST /admin/groups`: the change `POST /v1/groups` makes.
    pub(super) async fn make_group(&self, viewer: &Viewer<'_>, body: PageForm) -> Answer {
        let fields = match body.bytes().await {
            Ok(bytes) => fields_of::<MakeFields>(&bytes),
            Err(problem) => Err(problem),
        };
        let fields = match fields {
            Ok(fields) => fields,
            Err(problem) => return not_read(viewer, &problem, GROUPS_PATH),
        };
        let mut form = MakeForm {
            name: fields.name.unwrap_or_default(),
            description: fields.description.unwrap_or_default(),
            ..MakeForm::default()
        };
        let name = Group::new(&form.name);
        let description = Description::from_owned(
            // Copied once: what was typed stays in the form that may be
            // shown again.
            form.description.clone(),
        );
        if name.is_err() {
            form.name_error =
                Some("A Group's name is 1 to 256 bytes of UTF-8 without a control character.");
        }
        if description.is_err() {
            form.description_error = Some(DESCRIPTION_WORDS);
        }
        let (Ok(name), Ok(description)) = (name, description) else {
            return self
                .groups_with(viewer, StatusCode::BAD_REQUEST, None, &form)
                .await;
        };
        match self
            .api()
            .create_group(viewer.user, &name, &description)
            .await
        {
            Ok(group) => pages::see_other(&format!(
                "{}?changed={}",
                DashboardPath::Group(group.name.as_str()),
                GroupNotice::Created.word()
            )),
            Err(ApiError::Database(error)) => self.unavailable(viewer, &error),
            Err(refused) => not_changed(viewer, &refused, Back::ToList),
        }
    }

    /// `GET /admin/groups/<name>`.
    pub(super) async fn group_page(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<GroupParams, FormError>,
    ) -> Answer {
        let notice = query
            .ok()
            .and_then(|q| q.changed)
            .and_then(|word| GroupNotice::of(&word));
        self.group_with(viewer, name, StatusCode::OK, notice, &GroupForms::default())
            .await
    }

    async fn group_with(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        status: StatusCode,
        notice: Option<GroupNotice>,
        forms: &GroupForms,
    ) -> Answer {
        match self.read_group(name).await {
            Ok(Some(group)) => group_page(viewer, &group, status, notice, forms),
            Ok(None) => no_group(viewer, name),
            Err(error) => self.unavailable(viewer, &error),
        }
    }

    async fn read_group(
        &self,
        name: &str,
    ) -> Result<Option<GroupRead>, crate::platform_db::DbError> {
        match group_of(name) {
            Some(group) => self.api().groups().read(group.as_str()).await,
            None => Ok(None),
        }
    }

    /// `POST /admin/groups/<name>`: the change `POST /v1/groups/<name>`
    /// makes, its description.
    pub(super) async fn describe_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        body: PageForm,
    ) -> Answer {
        let Some(group) = group_of(name) else {
            return no_group(viewer, name);
        };
        let back = DashboardPath::Group(name).to_string();
        let fields = match body.bytes().await {
            Ok(bytes) => fields_of::<DescribeFields>(&bytes),
            Err(problem) => Err(problem),
        };
        let typed = match fields {
            Ok(fields) => fields.description.unwrap_or_default(),
            Err(problem) => return not_read(viewer, &problem, &back),
        };
        // Copied once: what was typed stays for the form shown again.
        let description = match Description::from_owned(typed.clone()) {
            Ok(description) => description,
            Err(_) => {
                let forms = GroupForms {
                    member: MemberForm::default(),
                    describe: Some(DescribeForm {
                        description: typed,
                        error: DESCRIPTION_WORDS,
                    }),
                };
                return self
                    .group_with(viewer, name, StatusCode::BAD_REQUEST, None, &forms)
                    .await;
            }
        };
        match self
            .api()
            .groups()
            .describe(group.as_str(), &description, viewer.user.id.as_str())
            .await
        {
            Ok(Described::Described { change, .. }) => {
                let notice = match change {
                    DescriptionChange::Changed => GroupNotice::Described,
                    DescriptionChange::Same => GroupNotice::Nothing,
                };
                pages::see_other(&format!(
                    "{}?changed={}",
                    DashboardPath::Group(group.as_str()),
                    notice.word()
                ))
            }
            Ok(Described::NotFound) => no_group(viewer, name),
            Err(error) => self.unavailable(viewer, &error),
        }
    }

    /// `POST /admin/groups/<name>/members`: the change `POST
    /// /v1/groups/<name>/members` makes with the one entry in `add`.
    pub(super) async fn add_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        body: PageForm,
    ) -> Answer {
        let Some(group) = group_of(name) else {
            return no_group(viewer, name);
        };
        let back = DashboardPath::Group(name).to_string();
        let fields = match body.bytes().await {
            Ok(bytes) => fields_of::<MemberFields>(&bytes),
            Err(problem) => Err(problem),
        };
        let fields = match fields {
            Ok(fields) => fields,
            Err(problem) => return not_read(viewer, &problem, &back),
        };
        let kind = fields
            .kind
            .as_deref()
            .and_then(EntryKind::of)
            .filter(|kind| matches!(kind, EntryKind::User | EntryKind::Email));
        let who = fields.who.unwrap_or_default();
        let asked = match kind {
            Some(EntryKind::User) => UserId::new(&who)
                .ok()
                .map(|id| Asked::Entry(Named::User(id))),
            Some(EntryKind::Email) if Address::check(&who).is_ok() => {
                // Copied once, into the change.
                Some(Asked::Email(who.clone()))
            }
            _ => None,
        };
        let Some(asked) = asked else {
            let who_error = match kind {
                None => "Choose whom to add: a person by email address or by user id.",
                Some(EntryKind::Email) => {
                    "An email address has exactly one @, with something on each side of it, and at most 256 bytes."
                }
                Some(_) => {
                    "A user id is 1 to 256 bytes without a control character, as `vibe whoami` shows it."
                }
            };
            let forms = GroupForms {
                member: MemberForm {
                    kind,
                    who,
                    who_error: Some(who_error),
                },
                describe: None,
            };
            return self
                .group_with(viewer, name, StatusCode::BAD_REQUEST, None, &forms)
                .await;
        };
        let change = Change {
            add: vec![asked],
            remove: Vec::new(),
        };
        self.change_members(viewer, &group, change, GroupNotice::Added)
            .await
    }

    /// `GET /admin/groups/<name>/members/remove?<kind>=<value>`: the page
    /// that asks before a member is taken out.
    pub(super) async fn confirm_remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        query: Result<MemberParams, FormError>,
    ) -> Answer {
        let group = match self.read_group(name).await {
            Ok(Some(group)) => group,
            Ok(None) => return no_group(viewer, name),
            Err(error) => return self.unavailable(viewer, &error),
        };
        let Some((kind, who)) = query.ok().and_then(MemberParams::asked) else {
            return not_a_member_address(viewer, name);
        };
        let held = group
            .members
            .iter()
            .find(|member| same_member(&member.named, kind, &who));
        confirm_remove_member(viewer, &group, kind, &who, held)
    }

    /// `POST /admin/groups/<name>/members/remove`: the change `POST
    /// /v1/groups/<name>/members` makes with the one entry in `remove`.
    pub(super) async fn remove_member(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        body: PageForm,
    ) -> Answer {
        let Some(group) = group_of(name) else {
            return no_group(viewer, name);
        };
        let back = DashboardPath::Group(name).to_string();
        let fields = match body.bytes().await {
            Ok(bytes) => fields_of::<MemberParams>(&bytes),
            Err(problem) => Err(problem),
        };
        let fields = match fields {
            Ok(fields) => fields,
            Err(problem) => return not_read(viewer, &problem, &back),
        };
        let asked = match fields.asked() {
            Some((EntryKind::User, id)) => UserId::new(&id)
                .ok()
                .map(|id| Asked::Entry(Named::User(id))),
            Some((_, email)) => Some(Asked::Email(email)),
            None => None,
        };
        let Some(asked) = asked else {
            return not_a_member_address(viewer, name);
        };
        let change = Change {
            add: Vec::new(),
            remove: vec![asked],
        };
        self.change_members(viewer, &group, change, GroupNotice::Removed)
            .await
    }

    async fn change_members(
        &self,
        viewer: &Viewer<'_>,
        group: &Group,
        change: Change,
        made: GroupNotice,
    ) -> Answer {
        match self.api().change_members(viewer.user, group, change).await {
            Ok(changed) => {
                let notice = if changed.added.is_empty() && changed.removed.is_empty() {
                    GroupNotice::Nothing
                } else {
                    made
                };
                pages::see_other(&format!(
                    "{}?changed={}",
                    DashboardPath::Group(group.as_str()),
                    notice.word()
                ))
            }
            Err(ApiError::Database(error)) => self.unavailable(viewer, &error),
            Err(refused) => not_changed(viewer, &refused, Back::ToGroup(group.as_str())),
        }
    }

    /// `GET /admin/groups/<name>/remove`: the page that asks before the
    /// Group is removed, with what goes with it.
    pub(super) async fn confirm_remove_group(&self, viewer: &Viewer<'_>, name: &str) -> Answer {
        match self.read_group(name).await {
            Ok(Some(group)) => confirm_remove_group(viewer, &group),
            Ok(None) => no_group(viewer, name),
            Err(error) => self.unavailable(viewer, &error),
        }
    }

    /// `POST /admin/groups/<name>/remove`: the change `DELETE
    /// /v1/groups/<name>` makes.
    pub(super) async fn remove_group(
        &self,
        viewer: &Viewer<'_>,
        name: &str,
        body: PageForm,
    ) -> Answer {
        let Some(group) = group_of(name) else {
            return no_group(viewer, name);
        };
        // The form holds nothing; it is read to its bound all the same.
        if let Err(problem) = body.bytes().await {
            return not_read(viewer, &problem, &DashboardPath::Group(name).to_string());
        }
        match self.api().remove_group(viewer.user, &group).await {
            Ok(removed) => pages::see_other(&format!(
                "{GROUPS_PATH}?{}",
                crate::query::write(&GroupParams {
                    changed: Some(GroupNotice::Removed.word().to_owned()),
                    group: Some(removed.name),
                })
                .unwrap_or_default()
            )),
            Err(ApiError::Database(error)) => self.unavailable(viewer, &error),
            Err(refused) => not_changed(viewer, &refused, Back::ToGroup(group.as_str())),
        }
    }
}

/// Whether `named` is the member `kind`/`who` names: an address compared
/// letter case ignored.
fn same_member(named: &Named, kind: EntryKind, who: &str) -> bool {
    match (named, kind) {
        (Named::User(id), EntryKind::User) => id.as_str() == who,
        (Named::Pending(address), EntryKind::Email) => address.is(who),
        _ => false,
    }
}

/// Where the way back of a page that did not change anything leads.
#[derive(Clone, Copy)]
enum Back<'a> {
    ToList,
    ToGroup(&'a str),
}

impl Back<'_> {
    fn path(self) -> String {
        match self {
            Self::ToList => GROUPS_PATH.to_owned(),
            Self::ToGroup(name) => DashboardPath::Group(name).to_string(),
        }
    }

    fn words(self) -> &'static str {
        match self {
            Self::ToList => "Back to the Groups",
            Self::ToGroup(_) => "Back to the Group",
        }
    }
}

/// A change the API refused: its status, its `reason`, words for a
/// person, the way back.
fn not_changed(viewer: &Viewer<'_>, refused: &ApiError, back: Back<'_>) -> Answer {
    let words = match refused {
        ApiError::NameTaken(_) => html! {
            "A Group of the platform with this name exists: choose another name. Nothing was made."
        },
        ApiError::TooMany(_) => html! {
            "The platform holds the 1,000 Groups it may hold: remove one that is no longer needed before making another."
        },
        ApiError::TooManyMembers(_) => html! {
            "A Group of the platform holds at most 1,000 members: take one out before adding another. Nothing was changed."
        },
        ApiError::AmbiguousEmail(email) => html! {
            "More than one person who signed in here has the email address " code { (email) }
            ": give the user id of the one you mean instead. Nothing was changed."
        },
        ApiError::LastAdministrator(_) => html! {
            "The Group is the last entry of the administrators' list: removing it would leave nobody able to administer the platform. Add another administrator on the installation's page first. Nothing was removed."
        },
        ApiError::LastContributorOf(applications) => html! {
            "The Group is the last Contributor of "
            @for (at, application) in applications.iter().enumerate() {
                @if at > 0 { ", " }
                code { (application.as_str()) }
            }
            ": removing it would leave nobody able to deploy there. Add another Contributor first. Nothing was removed."
        },
        ApiError::NoGroup => html! { "There is no Group of the platform of that name." },
        other => html! { (other.message()) },
    };
    let main = html! {
        (theme::state_title(Mark::Error, Icon::Cross, "Not changed"))
        p data-vm-error=(refused.reason().word()) role="alert" { (words) }
        div.actions {
            a.btn.primary data-vm-back href=(back.path()) {
                (Icon::Back.svg())
                (back.words())
            }
        }
    };
    pages::page(refused.status(), viewer, "Not changed", Layout::Card, &main)
}

/// A form that could not be read.
fn not_read(viewer: &Viewer<'_>, problem: &Unread, back: &str) -> Answer {
    let (status, reason, words) = match problem {
        Unread::TimedOut => (
            StatusCode::REQUEST_TIMEOUT,
            "timed-out",
            "The form did not arrive in time: send it again.",
        ),
        _ => (
            StatusCode::BAD_REQUEST,
            "malformed",
            "The form could not be read: send it again, with less.",
        ),
    };
    let main = html! {
        (theme::state_title(Mark::Error, Icon::Cross, "Not changed"))
        p data-vm-error=(reason) role="alert" { (words) }
        div.actions {
            a.btn.primary data-vm-back href=(back) {
                (Icon::Back.svg())
                "Back"
            }
        }
    };
    pages::page(status, viewer, "Not changed", Layout::Card, &main)
}

/// `400`: an address of a page that asks that names no member.
fn not_a_member_address(viewer: &Viewer<'_>, name: &str) -> Answer {
    let main = html! {
        (theme::state_title(Mark::Error, Icon::Cross, "Not a member"))
        p data-vm-error="malformed" role="alert" {
            "This address does not name a member: give one of user or email, once."
        }
        div.actions {
            a.btn.primary data-vm-back href=(DashboardPath::Group(name)) {
                (Icon::Back.svg())
                "Back to the Group"
            }
        }
    };
    pages::page(
        StatusCode::BAD_REQUEST,
        viewer,
        "Not a member",
        Layout::Card,
        &main,
    )
}

/// `404`: no Group of the platform of that name (also a name none could
/// have).
fn no_group(viewer: &Viewer<'_>, name: &str) -> Answer {
    let shown = group_of(name);
    section_page(
        StatusCode::NOT_FOUND,
        viewer,
        Section::Groups,
        "No such Group",
        &html! {
            (page_title("No such Group"))
            p data-vm-error="not-found" role="alert" {
                "There is no Group of the platform named "
                code { (shown.as_ref().map_or(name, Group::as_str)) } "."
            }
            div.actions {
                a.btn.primary data-vm-back href=(GROUPS_PATH) {
                    (Icon::Back.svg())
                    "Every Group"
                }
            }
        },
    )
}

/// What the Groups section lists: the platform's own, and under them the
/// directory's Groups seen so far.
struct Listed<'a> {
    groups: &'a [Summary],
    seen: &'a SeenList,
}

/// The directory's Groups the platform has been told of so far, each with
/// its name and the id to copy (the id alone when there is no name).
fn directory_list(seen: &SeenList) -> Markup {
    html! {
        section.section {
            h2 id="directory-groups-heading" { "Groups from the company's directory" }
            @if seen.groups.is_empty() {
                p.help { "The directory has told the platform of no Group yet: a Group shows here once a person in it signs in." }
            } @else {
                p.help { "The Groups the directory has told the platform of so far, as people in them signed in. A Grant or a list names one by its id." }
                ul.rows aria-labelledby="directory-groups-heading" {
                    @for group in &seen.groups {
                        li {
                            span.who-is {
                                (theme::icon(Icon::Group, "A Group from the directory:"))
                                span.lines data-vm-group-id=(group.group) {
                                    @if let Some(name) = &group.display_name {
                                        span.name { (name) }
                                        span.more { code.id { (group.group) } }
                                    } @else {
                                        code.id { (group.group) }
                                    }
                                }
                            }
                            @if let Some(email) = &group.email {
                                span.grant-who { code.id { (email) } }
                            }
                        }
                    }
                }
                @if seen.more {
                    p.help { "There are more: find one by its name with " code.cmd { "vibe admin directory-groups --query <text>" } "." }
                }
            }
        }
    }
}

/// The list: each Group with its description and its members' count, the
/// words that say what these are, the form that makes one, and the
/// directory's Groups seen.
fn groups_list(
    viewer: &Viewer<'_>,
    status: StatusCode,
    listed: &Listed<'_>,
    removed: Option<&str>,
    form: &MakeForm,
) -> Answer {
    let groups = listed.groups;
    let main = html! {
        (page_title("Groups of the platform"))
        @if let Some(removed) = removed {
            (theme::notice(
                Mark::Info,
                NoticeAttrs {
                    role: Some(Role::Status),
                    notice: Some(GroupNotice::Removed.word()),
                    ..NoticeAttrs::default()
                },
                html! { "The Group " code { (removed) } " was removed, with every entry that named it." },
            ))
        }
        @if groups.is_empty() {
            div.empty {
                p.first { "No Group of the platform is made yet." }
                p { "A Group of the platform gathers people by hand, for when the company's directory has no Group that fits: give it access to a Resource, share an Application with it, or make its members Platform administrators." }
            }
        } @else {
            p.lead { "The platform's own Groups, kept here by hand." }
            ul.rows {
                @for group in groups {
                    li data-vm-group=(group.name.as_str()) data-vm-members=(group.members) {
                        span.who-is {
                            (theme::icon(Icon::Group, "A Group of the platform:"))
                            span.lines {
                                a.name data-vm-details href=(DashboardPath::Group(group.name.as_str())) {
                                    (group.name.as_str())
                                }
                                @if !group.description.as_str().is_empty() {
                                    span.desc { (group.description.as_str()) }
                                }
                            }
                        }
                        span.grant-who {
                            (group.members) @if group.members == 1 { " member" } @else { " members" }
                        }
                    }
                }
            }
        }
        div.section { (make_form(form)) }
        (directory_list(listed.seen))
    };
    section_page(
        status,
        viewer,
        Section::Groups,
        "Groups of the platform",
        &main,
    )
}

/// The form that makes a Group.
fn make_form(form: &MakeForm) -> Markup {
    html! {
        form.card data-vm-form="group" aria-label="Make a Group of the platform" method="post" action=(GROUPS_PATH) {
            div.field {
                label for="name" { "Name" }
                div.control {
                    input id="name" type="text" name="name" value=(form.name) autocomplete="off" spellcheck="false"
                        aria-describedby=[form.name_error.map(|_| "name-error")]
                        aria-invalid=[form.name_error.is_some().then_some("true")];
                }
                @if let Some(words) = form.name_error { (field_error("name", words)) }
            }
            div.field {
                label for="description" { "Description" }
                p.help id="description-help" { "What the Group is for, in a sentence. Optional." }
                div.control {
                    textarea id="description" name="description" rows="3"
                        aria-describedby=(if form.description_error.is_some() { "description-help description-error" } else { "description-help" })
                        aria-invalid=[form.description_error.is_some().then_some("true")]
                    { (form.description) }
                }
                @if let Some(words) = form.description_error { (field_error("description", words)) }
            }
            div.form-actions { button type="submit" class="primary" { "Make Group" } }
        }
    }
}

/// The notice of `?changed=` on a Group's page.
fn group_notice(notice: GroupNotice) -> Markup {
    let words = match notice {
        GroupNotice::Created => "The Group was made: add its members below.",
        GroupNotice::Described => "The description was saved.",
        GroupNotice::Added => "The member was added.",
        GroupNotice::Removed => "The member was taken out.",
        GroupNotice::Nothing => "Nothing changed.",
    };
    theme::notice(
        Mark::Info,
        NoticeAttrs {
            role: Some(Role::Status),
            notice: Some(notice.word()),
            ..NoticeAttrs::default()
        },
        words,
    )
}

/// One member: whom it names, who added them and when, and the link to the
/// page that asks before they are taken out.
fn member_row(group: &Group, member: &Entry, viewer: &Viewer<'_>) -> Markup {
    let person = Person::of(
        &member.named,
        member.name.as_deref(),
        member.email.as_deref(),
        viewer.records_people(),
    );
    let kind = member.named.stored_kind().word();
    let who = member.named.stored_name();
    html! {
        li data-vm-member=(kind) data-vm-id=(who) {
            span.who-is { (person.row()) }
            span.grant-who {
                "added by " (added_by_words(&member.added_by)) " on "
                time datetime=(member.added_at.text()) { (when(member.added_at)) }
            }
            a.btn.quiet.danger data-vm-remove
                href={(DashboardPath::RemoveMember(group.as_str())) "?" (kind) "=" (theme::query_value(who))}
                aria-label={"Take out " (who)}
            {
                (Icon::Cross.svg())
                span { "Take out" }
            }
        }
    }
}

/// What names a Group: the administrators' list, each Grant with a link to
/// its Resource, each Application.
fn named_by(named: &NamedBy) -> Markup {
    html! {
        @if named.is_empty() {
            p data-vm-empty { "Nothing names this Group yet: give it access on a Resource's page, or share an Application with it." }
        } @else {
            ul.rows {
                @if named.administrators {
                    li {
                        span.who-is {
                            (Icon::Lock.svg())
                            span.lines { span { "On the " a href=(DashboardPattern::Installation.word()) { "administrators' list" } } }
                        }
                    }
                }
                @for grant in &named.grants {
                    li {
                        span.who-is {
                            (Icon::Database.svg())
                            span.lines {
                                span {
                                    span.lv-pill { (grant.access.word()) } " on "
                                    a href=(DashboardPath::AdminResource(grant.resource.as_str())) { (grant.resource.as_str()) }
                                }
                            }
                        }
                    }
                }
                @for application in &named.shared_with {
                    li {
                        span.who-is {
                            (Icon::Window.svg())
                            span.lines { span { "Shared with " code { (application.as_str()) } } }
                        }
                    }
                }
                @for application in &named.contributors {
                    li {
                        span.who-is {
                            (Icon::Window.svg())
                            span.lines { span { "Contributor of " code { (application.as_str()) } } }
                        }
                    }
                }
            }
        }
    }
}

/// `GET /admin/groups/<name>`.
fn group_page(
    viewer: &Viewer<'_>,
    group: &GroupRead,
    status: StatusCode,
    notice: Option<GroupNotice>,
    forms: &GroupForms,
) -> Answer {
    let name = group.name.as_str();
    let main = html! {
        (page_title(name))
        @if let Some(notice) = notice { (group_notice(notice)) }
        (describe_form(name, group.description.as_str(), forms.describe.as_ref()))
        section.section {
            h2 id="members-heading" { "Members" }
            @if group.members.is_empty() {
                p data-vm-empty { "No member yet: add a person below by email address or user id." }
            } @else {
                ul.rows aria-labelledby="members-heading" {
                    @for member in &group.members {
                        (member_row(&group.name, member, viewer))
                    }
                }
            }
        }
        div.section { (member_form(name, &forms.member)) }
        section.section data-vm-named-by {
            h2 { "What names it" }
            (named_by(&group.named_by))
        }
        details.more.page-details {
            summary { "Details" }
            dl.facts.big {
                dt { "Made" }
                dd {
                    "by " (added_by_words(&group.created_by)) " on "
                    time datetime=(group.created_at.text()) { (when(group.created_at)) }
                }
            }
        }
        div.actions {
            a.btn.quiet.back data-vm-back href=(GROUPS_PATH) {
                (Icon::Back.svg())
                "Back to the Groups"
            }
            a.btn.quiet.danger data-vm-remove-group href=(DashboardPath::RemoveGroup(name)) {
                (Icon::Stop.svg())
                "Remove this Group"
            }
        }
    };
    section_page(status, viewer, Section::Groups, name, &main)
}

/// The form that holds a Group's description and saves another: what was
/// typed, with its error, when it was not taken.
fn describe_form(name: &str, kept: &str, again: Option<&DescribeForm>) -> Markup {
    let (text, error) = match again {
        Some(again) => (again.description.as_str(), Some(again.error)),
        None => (kept, None),
    };
    html! {
        form data-vm-form="describe" aria-label="Describe the Group" method="post" action=(DashboardPath::Group(name)) {
            div.field {
                label for="group-description" { "Description" }
                div.control {
                    textarea id="group-description" name="description" rows="3"
                        aria-describedby=[error.map(|_| "description-error")]
                        aria-invalid=[error.map(|_| "true")]
                    { (text) }
                }
                @if let Some(words) = error { (field_error("description", words)) }
            }
            div.form-actions { button type="submit" { "Save description" } }
        }
    }
}

/// The form that adds a member.
fn member_form(name: &str, form: &MemberForm) -> Markup {
    let chosen = form.kind.unwrap_or(EntryKind::Email);
    html! {
        form.card data-vm-form="member" aria-label="Add a member" method="post" action=(DashboardPath::GroupMembers(name)) {
            div.field {
                label for="kind" { "Add" }
                div.control {
                    select id="kind" name="kind" {
                        @for (value, words) in [(EntryKind::Email, "A person, by email address"), (EntryKind::User, "A person, by user id")] {
                            option value=(value.word()) selected[value == chosen] { (words) }
                        }
                    }
                    (theme::chevron())
                }
            }
            div.field {
                label for="who" { "Address or id" }
                p.help id="who-help" { "An address works before the person has signed in." }
                div.control {
                    input id="who" type="text" name="who" value=(form.who) autocomplete="off" spellcheck="false"
                        aria-describedby=(if form.who_error.is_some() { "who-help who-error" } else { "who-help" })
                        aria-invalid=[form.who_error.is_some().then_some("true")];
                }
                @if let Some(words) = form.who_error { (field_error("who", words)) }
            }
            div.form-actions { button type="submit" class="primary" { "Add member" } }
        }
    }
}

/// `GET /admin/groups/<name>/members/remove`: the page that asks before a
/// member is taken out; of one who is not a member, that, with no form.
fn confirm_remove_member(
    viewer: &Viewer<'_>,
    group: &GroupRead,
    kind: EntryKind,
    who: &str,
    held: Option<&Entry>,
) -> Answer {
    let name = group.name.as_str();
    let title = format!("Take {who} out of {name}?");
    let main = match held {
        Some(_) => html! {
            div.confirm {
                (theme::state_title(Mark::Warn, Icon::Stop, &title))
                p.lead {
                    code { (who) } " stops holding what the Group holds at their next request, unless something else gives it to them."
                }
                div.actions {
                    form data-vm-form="remove-member" method="post" action=(DashboardPath::RemoveMember(name)) {
                        input type="hidden" name=(kind.word()) value=(who);
                        button type="submit" class="danger-fill" {
                            (Icon::Stop.svg())
                            "Take out"
                        }
                    }
                    a.btn.quiet data-vm-back href=(DashboardPath::Group(name)) { "Keep them" }
                }
            }
        },
        None => html! {
            div.confirm {
                (theme::state_title(Mark::Info, Icon::Unknown, &title))
                p.lead { code { (who) } " is not a member of " code { (name) } ", so there is nothing to take out." }
                div.actions {
                    a.btn.quiet data-vm-back href=(DashboardPath::Group(name)) { "Back to the Group" }
                }
            }
        },
    };
    pages::page(StatusCode::OK, viewer, &title, Layout::Card, &main)
}

/// `GET /admin/groups/<name>/remove`: what goes with the Group, and the
/// form that removes it.
fn confirm_remove_group(viewer: &Viewer<'_>, group: &GroupRead) -> Answer {
    let name = group.name.as_str();
    let title = format!("Remove the Group {name}?");
    let main = html! {
        div.confirm {
            (theme::state_title(Mark::Warn, Icon::Stop, &title))
            p.lead { "Its members stop holding what it holds at their next request, and every entry that names it goes with it." }
            @if !group.members.is_empty() {
                h2 { "Its members" }
                ul.rows {
                    @for member in &group.members {
                        li {
                            span.who-is {
                                (Person::of(
                                    &member.named,
                                    member.name.as_deref(),
                                    member.email.as_deref(),
                                    viewer.records_people(),
                                ).row())
                            }
                        }
                    }
                }
            }
            h2 { "What names it" }
            (named_by(&group.named_by))
            div.actions {
                form data-vm-form="remove-group" method="post" action=(DashboardPath::RemoveGroup(name)) {
                    button type="submit" class="danger-fill btn--danger" {
                        (Icon::Stop.svg())
                        "Remove " (name)
                    }
                }
                a.btn.quiet data-vm-back href=(DashboardPath::Group(name)) { "Keep it" }
            }
        }
    };
    pages::page(StatusCode::OK, viewer, &title, Layout::Card, &main)
}
