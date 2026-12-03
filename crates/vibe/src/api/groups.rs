//! The Groups of the platform's paths of the API (blackbox/CONTRACT.md,
//! "Groups of the platform: On the platform's API"): the listing, every
//! User's; making, reading, describing, changing the members of and
//! removing one, a Platform administrator's. What they do is
//! crate::groups'.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::error::{ApiError, Full, Taken};
use super::extract::{Administrator, ApiJson, Signed};
use super::forms::{
    ChangeIn, DESCRIBE_FORM, DescribeIn, FormProblem, GROUP_FORM, GroupIn, MEMBERS_FORM, OfMembers,
};
use super::inputs::{Named, PathName};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::groups::{
    Described, GroupRead, GroupView, ListView, Made, MembersChanged, MembersChangedView, Removed,
    RemovedView,
};
use crate::resource_name::Group;
use crate::user::User;
use crate::who::{Entry, EntryView};

/// A Group of the platform's name in the path, `{name}`: percent-decoded
/// strictly, once, as a Grant's Group is; what cannot be a Group's name is
/// no Group (`404`).
pub(crate) struct GroupName(pub(crate) Group);

impl PathName for GroupName {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        super::inputs::group_segment(text).map(Self)
    }

    fn missing() -> ApiError {
        ApiError::NoGroup
    }
}

/// `GET /v1/groups`: every signed-in User's.
pub(super) async fn list<H: ApiHost>(
    _signed: Signed,
    State(host): State<Arc<H>>,
) -> Result<Answer, ApiError> {
    let groups = host.api().groups().list().await?;
    Ok(Answer::json(StatusCode::OK, &ListView::of(&groups)))
}

/// `POST /v1/groups`.
pub(super) async fn create<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    body: ApiJson<GroupIn>,
) -> Result<Answer, ApiError> {
    let asked = body.read()?.read().map_err(|problem| ApiError::Invalid {
        problem,
        form: GROUP_FORM,
    })?;
    let group = host
        .api()
        .create_group(&administrator.user, &asked.name, &asked.description)
        .await?;
    Ok(Answer::json(StatusCode::CREATED, &GroupView::of(&group)))
}

/// `GET /v1/groups/<name>`.
pub(super) async fn show<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(GroupName(name)): Named<GroupName>,
) -> Result<Answer, ApiError> {
    let group = host
        .api()
        .groups()
        .read(name.as_str())
        .await?
        .ok_or(ApiError::NoGroup)?;
    Ok(Answer::json(StatusCode::OK, &GroupView::of(&group)))
}

/// `POST /v1/groups/<name>`: its description.
pub(super) async fn describe<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(GroupName(name)): Named<GroupName>,
    body: ApiJson<DescribeIn>,
) -> Result<Answer, ApiError> {
    let description = body.read()?.read().map_err(|problem| ApiError::Invalid {
        problem,
        form: DESCRIBE_FORM,
    })?;
    match host
        .api()
        .groups()
        .describe(name.as_str(), &description, administrator.user.id.as_str())
        .await?
    {
        Described::Described { group, .. } => {
            Ok(Answer::json(StatusCode::OK, &GroupView::of(&group)))
        }
        Described::NotFound => Err(ApiError::NoGroup),
    }
}

/// `POST /v1/groups/<name>/members`.
pub(super) async fn members<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(GroupName(name)): Named<GroupName>,
    body: ApiJson<ChangeIn<OfMembers>>,
) -> Result<Answer, ApiError> {
    let change = body
        .read()?
        .into_members_change()
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: MEMBERS_FORM,
        })?;
    let changed = host
        .api()
        .change_members(&administrator.user, &name, change)
        .await?;
    Ok(Answer::json(
        StatusCode::OK,
        &MembersChangedView {
            group: GroupView::of(&changed.group),
            added: changed.added.iter().map(EntryView::of).collect(),
            removed: changed.removed.iter().map(EntryView::of).collect(),
        },
    ))
}

/// `DELETE /v1/groups/<name>`.
pub(super) async fn remove<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(GroupName(name)): Named<GroupName>,
) -> Result<Answer, ApiError> {
    let group = host.api().remove_group(&administrator.user, &name).await?;
    Ok(Answer::json(
        StatusCode::OK,
        &RemovedView {
            removed: GroupView::of(&group),
        },
    ))
}

/// A change of members made: the Group after it, and what it added and
/// removed.
pub(crate) struct MembersMade {
    pub(crate) group: Box<GroupRead>,
    pub(crate) added: Vec<Entry>,
    pub(crate) removed: Vec<Entry>,
}

impl Api {
    /// Makes a Group of the platform, by `user`: the API's and the
    /// Dashboard's one way.
    pub(crate) async fn create_group(
        &self,
        user: &User,
        name: &Group,
        description: &crate::platform_groups::Description,
    ) -> Result<Box<GroupRead>, ApiError> {
        match self
            .groups()
            .create(name, description, user.id.as_str())
            .await?
        {
            Made::Made(group) => Ok(group),
            Made::NameTaken => Err(ApiError::NameTaken(Taken::Group)),
            Made::TooMany => Err(ApiError::TooMany(Full::Groups)),
        }
    }

    /// Changes a Group of the platform's members, by `user`.
    pub(crate) async fn change_members(
        &self,
        user: &User,
        name: &Group,
        change: crate::administrators::Change,
    ) -> Result<MembersMade, ApiError> {
        match self
            .groups()
            .change_members(name.as_str(), change, user.id.as_str())
            .await?
        {
            MembersChanged::Changed {
                group,
                added,
                removed,
            } => Ok(MembersMade {
                group,
                added,
                removed,
            }),
            MembersChanged::NotFound => Err(ApiError::NoGroup),
            MembersChanged::AmbiguousEmail(email) => Err(ApiError::AmbiguousEmail(email)),
            MembersChanged::SameInBoth(person) => Err(ApiError::Invalid {
                problem: FormProblem::SameInBoth { person },
                form: MEMBERS_FORM,
            }),
            MembersChanged::TooMany(added) => Err(ApiError::TooManyMembers(added)),
        }
    }

    /// Removes a Group of the platform and every entry that names it, by
    /// `user`.
    pub(crate) async fn remove_group(
        &self,
        user: &User,
        name: &Group,
    ) -> Result<Box<GroupRead>, ApiError> {
        match self
            .groups()
            .remove(name.as_str(), user.id.as_str())
            .await?
        {
            Removed::Removed(group) => Ok(group),
            Removed::NotFound => Err(ApiError::NoGroup),
            Removed::LastAdministrator(entries) => Err(ApiError::LastAdministrator(entries)),
            Removed::LastContributor(applications) => {
                Err(ApiError::LastContributorOf(applications))
            }
        }
    }
}
