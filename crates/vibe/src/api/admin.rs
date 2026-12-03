use std::borrow::Cow;
use std::sync::Arc;

use crate::registry::ApplicationName;

use axum::extract::State;
use hyper::StatusCode;
use serde::{Deserialize, Serialize};

use super::error::{ApiError, Unavailable};
use super::extract::Administrator;
use super::inputs::{ApiQuery, Named, ResourcePath};
use super::queries::{
    ApplicationsPageQuery, DirectoryGroupsQuery, HolderQuery, LogParams, LogQuery,
    OperationLogLimit, ResourcesPageQuery,
};
use super::wire::{
    AdminApplicationView, AdminApplicationsView, AdminGrant, AdminLocation, AdminResourceView,
    AdminResourcesView, Backend, DisabledView, EntryView, GroupGrantView, HolderGrantsView,
    SharedCountsView, UsageView,
};
use super::{ADMIN_READ_TIME, Api, ApiHost, MAX_GRANTS_LISTED, took_too_long};
use crate::answer::Answer;
use crate::calendar::Timestamp;
use crate::log;
use crate::oplog::{LoggedEntry, Older};
use crate::platform_db::DbError;
use crate::registry::{AdminApplication, DeclaredAccess};
use crate::resource_name::ResourceName;
use crate::resources::{self, GrantsPage, ResourceKind};
use crate::storage::directory::{Problem, Refused};
use crate::who::{HolderView, People, Resolved};

/// The most Grants a Resource's administrator view shows.
const MAX_GRANTS_SHOWN: usize = 200;

/// The most one page of `GET /v1/admin/resources` may hold.
const MAX_ADMIN_LIST_BYTES: usize = 4 * 1024 * 1024;

/// One Resource's page: what `GET /v1/admin/resources/<name>` answers of
/// it, and every Grant `GET /v1/resources/<name>/grants` answers (up to
/// 1,000), for the Dashboard's page of it.
pub(crate) struct AdminResourcePage {
    pub name: ResourceName,
    pub kind: ResourceKind,
    pub description: String,
    pub owner: String,
    pub contact: String,
    pub created_by: String,
    pub created_at: Timestamp,
    pub usable: bool,
    pub problem: Option<&'static str>,
    pub logins: Option<resources::Logins>,
    pub location: Option<AdminLocation>,
    pub grants: Vec<resources::GrantEntry>,
    /// The name and email of each person among the Grants' holders.
    pub people: People,
    pub grants_more: usize,
}

/// A Grant as a Platform administrator's view of a Resource answers it.
/// Copied once (the view is owned by its answer, the page by its own).
fn admin_grant(entry: &resources::GrantEntry, people: &People) -> AdminGrant {
    AdminGrant {
        holder: HolderView::of(&entry.holder, people.shown(&entry.holder)).into_owned(),
        access: entry.level,
        granted_by: entry.granted_by.as_deref().map(str::to_owned),
        granted_at: entry.granted_at,
    }
}

impl AdminResourcePage {
    /// What `GET /v1/admin/resources/<name>` answers of it: the first 200
    /// Grants, and how many more.
    fn view(&self) -> AdminResourceView {
        let shown = self.grants.len().min(MAX_GRANTS_SHOWN);
        let entries = self.grants.get(..shown).unwrap_or(self.grants.as_slice());
        AdminResourceView {
            name: self.name.as_str().to_owned(),
            kind: self.kind,
            description: self.description.clone(),
            owner: self.owner.clone(),
            contact: self.contact.clone(),
            created_by: self.created_by.clone(),
            created_at: self.created_at,
            usable: self.usable,
            problem: self.problem.map(str::to_owned),
            logins: self.logins,
            location: self.location.as_ref().map(|location| AdminLocation {
                backend: location.backend,
                directory: location.directory.clone(),
            }),
            grants: entries
                .iter()
                .map(|entry| admin_grant(entry, &self.people))
                .collect(),
            grants_more: self.grants_more + (self.grants.len() - shown),
        }
    }
}

/// Why a Resource's page or the list of them answered nothing.
pub(crate) enum AdminResourceRead {
    Found(Box<AdminResourcePage>),
    NoSuchResource,
    /// The Grants on this Resource cannot be told now.
    Unknown(ResourceName),
    Failed(DbError),
}

/// A Storage Resource's problem as "Storage: When the directory cannot be
/// used" names it in an administrator's answer.
fn directory_problem_word(problem: Problem) -> &'static str {
    match problem {
        Problem::Missing => Refused::Missing,
        Problem::Link => Refused::Link,
        Problem::OutsideStorageRoot => Refused::Outside,
        Problem::NotADirectory => Refused::NotADirectory,
        Problem::NotMarked | Problem::MarkedForAnother => Refused::InUse,
        Problem::NoAnswer => Refused::Unusable,
    }
    .reason()
    .word()
}

/// The largest answer of `GET /v1/operation-log`: 4 MiB.
const MAX_LOG_ANSWER_BYTES: usize = 4 * 1024 * 1024;

/// The most Resources of an Application's Declared access the list of
/// every Application shows.
const MAX_DECLARED_LISTED: usize = 200;

/// The most Applications to a page of the list of every Application.
pub(crate) const MAX_ADMIN_PAGE: u8 = 100;

/// What `GET /v1/operation-log` answers: the page of entries, oldest first,
/// and the tool reads it as the same type.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct EntriesView {
    pub(crate) entries: Vec<LoggedEntry>,
    /// The `id` of the first entry answered when an older one matches.
    pub(crate) earlier: Option<i64>,
}

/// A Declared access as stored, read by the one reader the serving path
/// reads it with ([`DeclaredAccess::stored`]: an entry it cannot read is
/// left out), cut to its first [`MAX_DECLARED_LISTED`] Resources by name
/// (byte order, as the map keeps them), and how many more of the readable
/// ones it declares.
fn cut_declared(stored: Option<DeclaredAccess>) -> CutDeclared {
    let Some(mut declared) = stored else {
        return CutDeclared {
            access: None,
            more: 0,
        };
    };
    let more = declared.resources.len().saturating_sub(MAX_DECLARED_LISTED);
    if more > 0 {
        declared.resources = std::mem::take(&mut declared.resources)
            .into_iter()
            .take(MAX_DECLARED_LISTED)
            .collect();
    }
    CutDeclared {
        access: Some(declared),
        more,
    }
}

/// A Declared access cut, and how many more Resources it declares than are
/// kept.
pub(crate) struct CutDeclared {
    pub access: Option<DeclaredAccess>,
    pub more: usize,
}

/// Why a reading for Platform administrators answered nothing.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AdminRead {
    /// [`ADMIN_READINGS`] readings run already: answered at once.
    #[error("the most readings run already")]
    Busy,
    /// It passed its [`ADMIN_READ_TIME`] in the platform database and was
    /// ended.
    #[error("the reading passed its time in the platform database")]
    TooLong(#[source] DbError),
    /// The platform database could not be read.
    #[error("the platform database could not be read")]
    Failed(#[source] DbError),
}

impl From<AdminRead> for ApiError {
    fn from(error: AdminRead) -> Self {
        match error {
            AdminRead::Busy => Self::Unavailable(Unavailable::ReadingsBusy),
            AdminRead::TooLong(_) => Self::Unavailable(Unavailable::ReadingTookTooLong),
            AdminRead::Failed(error) => Self::Database(error),
        }
    }
}

/// `GET /v1/admin/resources`, by a Platform administrator.
pub(super) async fn resources_list<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    page: Result<ApiQuery<ResourcesPageQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api().admin_resources(page.map(|page| page.0)).await
}

/// `GET /v1/admin/resources/<name>`, by a Platform administrator.
pub(super) async fn resource<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
) -> Result<Answer, ApiError> {
    host.api().admin_resource(&name).await
}

/// `GET /v1/admin/grants?group=<group>`, by a Platform administrator.
pub(super) async fn grants<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    query: Result<ApiQuery<HolderQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api().admin_grants(query.map(|query| query.0)).await
}

/// `GET /v1/directory-groups`, by a Platform administrator: the directory
/// Groups the platform has been told of, so that an administrator finds a
/// Group's id by its name.
pub(super) async fn directory_groups<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    query: Result<ApiQuery<DirectoryGroupsQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    let query = query?.0;
    let asked = query.q.as_deref().filter(|q| !q.is_empty());
    if asked.is_some_and(|q| q.len() > crate::oidc::directory::MAX_QUERY_BYTES) {
        return Err(ApiError::BadQuery("q is too long".to_owned()));
    }
    let seen = host.api().directory_groups(asked).await?;
    Ok(Answer::json(StatusCode::OK, &seen))
}

/// `GET /v1/operation-log`, by a Platform administrator.
pub(super) async fn operation_log<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    filters: Result<ApiQuery<LogParams>, ApiError>,
    limit: Result<ApiQuery<OperationLogLimit>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .operation_log(filters.map(|f| f.0), limit.map(|l| l.0))
        .await
}

/// `GET /v1/admin/applications`, by a Platform administrator.
pub(super) async fn applications<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    page: Result<ApiQuery<ApplicationsPageQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api().every_application(page.map(|page| page.0)).await
}

/// Which Applications a reading of every Application reads.
#[derive(Clone, Copy)]
pub(crate) enum Which<'a> {
    /// A page: those whose name comes after this one (from the first
    /// without it).
    After(Option<&'a str>),
    /// The one Application of this name.
    Named(&'a ApplicationName),
}

/// A page of every Application, as read: its Applications by name, each
/// one's Declared access cut and how many more it declares, and whether
/// more Applications come after them.
pub(crate) struct EveryApplication {
    pub rows: Vec<AdminApplication>,
    pub declared: Vec<CutDeclared>,
    pub more: bool,
}

impl EveryApplication {
    /// The API's `next`: the last Application's name when more come after
    /// it.
    pub fn next(&self) -> Option<&str> {
        if self.more {
            self.rows.last().map(|a| a.name.as_str())
        } else {
            None
        }
    }
}

impl Api {
    /// `GET /v1/admin/resources` (blackbox/CONTRACT.md, "Resources and
    /// Grants in full: Listing, for administrators").
    pub(super) async fn admin_resources(
        &self,
        page: Result<ResourcesPageQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let page = page?.into_page();
        match self
            .read_admin_resources(page.after.as_deref(), page.limit)
            .await
        {
            Ok(read) => Ok(Answer::json(StatusCode::OK, &read)),
            Err(AdminResourceRead::Unknown(name)) => Err(ApiError::grants_unknown(&name)),
            Err(AdminResourceRead::Failed(error)) => Err(error.into()),
            Err(AdminResourceRead::NoSuchResource | AdminResourceRead::Found(_)) => {
                Err(DbError::unexpected("a list of Resources is not one Resource").into())
            }
        }
    }

    /// One page of every Resource, as `GET /v1/admin/resources` answers it,
    /// from the same reading the Dashboard's list shows: Grants memory does
    /// not know are read back first, within the request's bound.
    pub(crate) async fn read_admin_resources(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<AdminResourcesView, AdminResourceRead> {
        let all: Vec<_> = self
            .resources
            .list()
            .into_iter()
            .filter(|r| after.is_none_or(|after| r.name.as_str() > after))
            .collect();
        let deadline = resources::read_back_deadline();
        let mut remaining = all.into_iter().peekable();
        // First the page's Resources and their Grants, from memory (each
        // read back first when it is not known)...
        let mut pages = Vec::new();
        while pages.len() < limit {
            let Some(resource) = remaining.next() else {
                break;
            };
            match self.resources.read_back(&resource, deadline).await {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => continue,
                resources::ReadBack::Unknown => {
                    return Err(AdminResourceRead::Unknown(resource.name.clone()));
                }
            }
            let Some(page) = resource.grants_page(MAX_GRANTS_SHOWN) else {
                return Err(AdminResourceRead::Unknown(resource.name.clone()));
            };
            pages.push((resource, page));
        }
        // ...then the people among the holders of all of them, in one query
        // for the page (none when no Grant is a person's)...
        let holders: Vec<&crate::who::Named> = pages
            .iter()
            .flat_map(|(_, page)| page.entries.iter().map(|entry| &entry.holder))
            .collect();
        let people = self
            .resources
            .people(holders.into_iter())
            .await
            .map_err(AdminResourceRead::Failed)?;
        // ...then the views, as many as the bound on the answer's bytes
        // takes.
        let mut views: Vec<AdminResourceView> = Vec::new();
        // The envelope's own bytes, and one comma between Resources.
        let budget = MAX_ADMIN_LIST_BYTES.saturating_sub(256);
        let mut used = 0usize;
        let mut stopped_early = false;
        for (resource, page) in &pages {
            let view = self.admin_resource_view_with(resource, &page.entries, &people, page.more);
            // Measured once here, and dropped from the end by that size.
            let size = serde_json::to_vec(&view).map_or(0, |body| body.len()) + 1;
            if !views.is_empty() && used.saturating_add(size) > budget {
                stopped_early = true;
                break;
            }
            used = used.saturating_add(size);
            views.push(view);
        }
        let next = if stopped_early || remaining.peek().is_some() {
            views.last().map(|view| view.name.clone())
        } else {
            None
        };
        Ok(AdminResourcesView {
            resources: views,
            next,
        })
    }

    /// `GET /v1/admin/resources/<name>`.
    pub(super) async fn admin_resource(&self, name: &ResourceName) -> Result<Answer, ApiError> {
        match self.read_admin_resource(name).await {
            AdminResourceRead::Found(read) => Ok(Answer::json(StatusCode::OK, &read.view())),
            AdminResourceRead::NoSuchResource => Err(ApiError::NoResource),
            AdminResourceRead::Unknown(name) => Err(ApiError::grants_unknown(&name)),
            AdminResourceRead::Failed(error) => Err(error.into()),
        }
    }

    /// One Resource as `GET /v1/admin/resources/<name>` answers it and
    /// every Grant `GET /v1/resources/<name>/grants` answers, from the same
    /// readings the API makes; the Dashboard's page of it.
    pub(crate) async fn read_admin_resource(&self, name: &ResourceName) -> AdminResourceRead {
        let resource = match self.resources.find(name).await {
            Ok(Some(resource)) => resource,
            Ok(None) => return AdminResourceRead::NoSuchResource,
            Err(error) => return AdminResourceRead::Failed(error),
        };
        match self
            .resources
            .read_back(&resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return AdminResourceRead::NoSuchResource,
            resources::ReadBack::Unknown => {
                return AdminResourceRead::Unknown(resource.name.clone());
            }
        }
        // One reading of the Grants: the page shows the 1,000, and the
        // API's view it (when the API asks) takes the first 200 of them.
        let Some(GrantsPage {
            entries: grants,
            more: grants_more,
        }) = resource.grants_page(MAX_GRANTS_LISTED)
        else {
            return AdminResourceRead::Unknown(resource.name.clone());
        };
        let people = match self
            .resources
            .people(grants.iter().map(|entry| &entry.holder))
            .await
        {
            Ok(people) => people,
            Err(error) => return AdminResourceRead::Failed(error),
        };
        let (usable, problem) = match resource.kind {
            ResourceKind::Storage => {
                let problem = resource
                    .storage()
                    .and_then(|directory| directory.problem())
                    .map(directory_problem_word);
                (problem.is_none(), problem)
            }
            ResourceKind::Postgres => (resource.unserved().is_none(), resource.unserved()),
        };
        let location = resource.storage().map(|directory| AdminLocation {
            backend: Backend::Directory,
            directory: directory.path().to_string_lossy().into_owned(),
        });
        AdminResourceRead::Found(Box::new(AdminResourcePage {
            name: resource.name.clone(),
            kind: resource.kind,
            description: resource.description().to_string(),
            owner: resource.owner().to_string(),
            contact: resource.contact().to_string(),
            created_by: resource.created_by.clone(),
            created_at: resource.created_at,
            usable,
            problem,
            logins: resource.logins(),
            location,
            grants,
            people,
            grants_more,
        }))
    }

    /// A Resource as a Platform administrator sees it; `None` while its
    /// Grants are not known.
    /// The people among its holders are read in one query, none when no
    /// Grant is a person's.
    pub(super) async fn admin_resource_view(
        &self,
        resource: &resources::Resource,
    ) -> Result<Option<AdminResourceView>, DbError> {
        let Some(GrantsPage {
            entries: grants,
            more: grants_more,
        }) = resource.grants_page(MAX_GRANTS_SHOWN)
        else {
            return Ok(None);
        };
        let people = self
            .resources
            .people(grants.iter().map(|entry| &entry.holder))
            .await?;
        Ok(Some(self.admin_resource_view_with(
            resource,
            &grants,
            &people,
            grants_more,
        )))
    }

    /// A Resource as a Platform administrator sees it, from Grants already
    /// read: the first 200 of `entries`, and `grants_more` beyond them.
    fn admin_resource_view_with(
        &self,
        resource: &resources::Resource,
        entries: &[resources::GrantEntry],
        people: &People,
        grants_more: usize,
    ) -> AdminResourceView {
        let (usable, problem) = match resource.kind {
            ResourceKind::Storage => {
                let problem = resource
                    .storage()
                    .and_then(|directory| directory.problem())
                    .map(directory_problem_word);
                (problem.is_none(), problem)
            }
            ResourceKind::Postgres => (resource.unserved().is_none(), resource.unserved()),
        };
        let location = resource.storage().map(|directory| AdminLocation {
            backend: Backend::Directory,
            directory: directory.path().to_string_lossy().into_owned(),
        });
        // Copied once per entry the view shows (at most 200): the view is
        // owned by its answer, the page by its own.
        let grants = entries
            .iter()
            .map(|entry| admin_grant(entry, people))
            .collect();
        AdminResourceView {
            name: resource.name.as_str().to_owned(),
            kind: resource.kind,
            description: resource.description().to_string(),
            owner: resource.owner().to_string(),
            contact: resource.contact().to_string(),
            created_by: resource.created_by.clone(),
            created_at: resource.created_at,
            usable,
            problem: problem.map(str::to_owned),
            logins: resource.logins(),
            location,
            grants,
            grants_more,
        }
    }

    /// `GET /v1/admin/grants?group=<group>` (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: The Grants of a Group"): every Grant
    /// the Group holds, by Resource's name, from memory; a Resource whose
    /// Grants are not known is read back, and `503` while it still is not.
    pub(super) async fn admin_grants(
        &self,
        query: Result<HolderQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let asked = query?
            .holder()
            .map_err(|problem| ApiError::BadQuery(problem.0.to_owned()))?;
        let holder = match self.resources.resolved(asked).await? {
            Resolved::Named(named) => named,
            Resolved::Ambiguous(email) => return Err(ApiError::AmbiguousEmail(email)),
            Resolved::NotAnAddress => {
                return Err(ApiError::BadQuery("email is not an address".to_owned()));
            }
        };
        let holder = &holder;
        let deadline = resources::read_back_deadline();
        let mut grants = Vec::new();
        for resource in self.resources.list() {
            match self.resources.read_back(&resource, deadline).await {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => continue,
                resources::ReadBack::Unknown => {
                    return Err(ApiError::grants_unknown(&resource.name));
                }
            }
            let Some(entry) = resource.grant_named(holder) else {
                return Err(ApiError::grants_unknown(&resource.name));
            };
            if let Some(entry) = entry {
                grants.push(GroupGrantView {
                    resource: resource.name.as_str().to_owned(),
                    kind: resource.kind,
                    access: entry.level,
                    granted_by: entry.granted_by.map(|who| who.to_string()),
                    granted_at: entry.granted_at,
                });
            }
        }
        let people = self.resources.people(std::iter::once(holder)).await?;
        Ok(Answer::json(
            StatusCode::OK,
            &HolderGrantsView {
                holder: HolderView::of(holder, people.shown(holder)),
                grants,
            },
        ))
    }

    /// `GET /v1/operation-log`, by a Platform administrator, with its
    /// filters (blackbox/CONTRACT.md, "What Platform administrators see and
    /// stop: Reading the Operation log").
    pub(super) async fn operation_log(
        &self,
        filters: Result<LogParams, ApiError>,
        limit: Result<OperationLogLimit, ApiError>,
    ) -> Result<Answer, ApiError> {
        let asked = filters?
            .into_asked(&limit?)
            .map_err(|problem| ApiError::BadQuery(problem.message()))?;
        match self.read_operation_log(&asked).await {
            Ok(view) => Ok(Answer::json(StatusCode::OK, &view)),
            Err(error) => Err(error.into()),
        }
    }

    /// One reading of the Operation log for Platform administrators, as
    /// `GET /v1/operation-log` answers it and the Dashboard's page shows
    /// it: one of the [`ADMIN_READINGS`] at once, within
    /// [`ADMIN_READ_TIME`], at most 4 MiB written as the API writes it.
    /// The entries (oldest first) and `earlier`.
    pub(crate) async fn read_operation_log(
        &self,
        asked: &LogQuery,
    ) -> Result<EntriesView, AdminRead> {
        let Some(_permit) = self.reading() else {
            return Err(AdminRead::Busy);
        };
        let filter = asked.filter();
        // What the answer holds besides its entries: `{"entries":[],
        // "earlier":<id>}`, the id at most 20 digits.
        let envelope = 64;
        let max_bytes = MAX_LOG_ANSWER_BYTES - envelope;
        match self.log.filtered(&filter, max_bytes, ADMIN_READ_TIME).await {
            Ok(read) => {
                let earlier = if read.older == Older::Match {
                    read.entries.first().map(|e| e.id)
                } else {
                    None
                };
                Ok(EntriesView {
                    entries: read.entries,
                    earlier,
                })
            }
            Err(error) => {
                log::report(&crate::platform_db::PlatformDatabaseFailed {
                    error: error.to_string(),
                });
                if took_too_long(&error) {
                    Err(AdminRead::TooLong(error))
                } else {
                    Err(AdminRead::Failed(error))
                }
            }
        }
    }

    /// One of the [`ADMIN_READINGS`] readings for Platform administrators
    /// at once, if one is free.
    fn reading(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.readings.try_acquire().ok()
    }

    /// `GET /v1/admin/applications`, by a Platform administrator
    /// (blackbox/CONTRACT.md, "Every Application, on the platform's API").
    pub(super) async fn every_application(
        &self,
        page: Result<ApplicationsPageQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let page = page?.into_page();
        let read = match self
            .read_every_application(Which::After(page.after.as_deref()), page.limit)
            .await
        {
            Ok(read) => read,
            Err(AdminRead::Busy) => return Err(ApiError::Unavailable(Unavailable::ReadingsBusy)),
            Err(AdminRead::TooLong(error) | AdminRead::Failed(error)) => {
                return Err(error.into());
            }
        };
        let applications = read
            .rows
            .iter()
            .zip(read.declared.iter())
            .map(|(application, declared)| {
                self.admin_view(application, declared.access.as_ref(), declared.more)
            })
            .collect();
        Ok(Answer::json(
            StatusCode::OK,
            &AdminApplicationsView {
                applications,
                next: read.next().map(Cow::Borrowed),
            },
        ))
    }

    /// One reading of every Application for Platform administrators, as
    /// `GET /v1/admin/applications` answers it and the Dashboard's pages
    /// show it (`which`: a page after a name, or the one Application of a
    /// name): one of the [`ADMIN_READINGS`] at once, within
    /// [`ADMIN_READ_TIME`], each Declared access cut ([`cut_declared`]).
    pub(crate) async fn read_every_application(
        &self,
        which: Which<'_>,
        limit: u8,
    ) -> Result<EveryApplication, AdminRead> {
        let Some(_permit) = self.reading() else {
            return Err(AdminRead::Busy);
        };
        let fetched = i64::from(limit).saturating_add(1);
        let (after, only) = match which {
            Which::After(after) => (after, None),
            Which::Named(name) => (None, Some(name)),
        };
        let mut rows = match self
            .registry
            .every_application(after, only, fetched, ADMIN_READ_TIME)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                log::report(&crate::platform_db::PlatformDatabaseFailed {
                    error: error.to_string(),
                });
                return Err(if took_too_long(&error) {
                    AdminRead::TooLong(error)
                } else {
                    AdminRead::Failed(error)
                });
            }
        };
        let limit = usize::from(limit);
        let more = rows.len() > limit;
        rows.truncate(limit);
        // Taken out of what was read, not copied.
        let declared: Vec<CutDeclared> = rows
            .iter_mut()
            .map(|application| cut_declared(application.declared_access.take()))
            .collect();
        Ok(EveryApplication {
            rows,
            declared,
            more,
        })
    }

    /// An Application of the list of every Application, its Declared
    /// access already cut ([`cut_declared`]).
    fn admin_view<'a>(
        &self,
        application: &'a AdminApplication,
        declared_access: Option<&DeclaredAccess>,
        declared_more: usize,
    ) -> AdminApplicationView<'a> {
        AdminApplicationView {
            name: Cow::Borrowed(&application.name),
            description: application.description.as_deref().map(Cow::Borrowed),
            address: Cow::Owned(format!("{}.{}", application.name, self.domain)),
            created_by: Cow::Borrowed(&application.created_by),
            created_at: application.created_at,
            serving_version: application.serving_version,
            latest_version: application.latest_version,
            // At most MAX_DECLARED_LISTED entries, copied from the page read:
            // the view owns what it writes.
            declared_access: declared_access.cloned(),
            declared_more,
            contributors: application.contributors.iter().map(EntryView::of).collect(),
            shared_with: SharedCountsView {
                everyone: application.everyone,
                groups: application.groups,
                people: application.people,
            },
            disabled: application.disabled.as_ref().map(DisabledView::of),
            usage: UsageView {
                days: 30,
                from: application.usage_from,
                requests: application.requests,
                users: application.users,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EntriesView;
    use crate::oplog::testing::{failed, refused};

    /// The page of the Operation log: its entries, then `earlier`, written
    /// and read as one type by the API and the tool.
    #[test]
    fn the_operation_log_page_is_written_and_read_as_one_type() {
        let page = EntriesView {
            entries: vec![refused(), failed()],
            earlier: Some(41),
        };
        let text = serde_json::to_string(&page).unwrap_or_default();
        assert!(text.starts_with("{\"entries\":[{\"id\":41,"), "{text}");
        assert!(text.ends_with("],\"earlier\":41}"), "{text}");
        let read: Result<EntriesView, _> = serde_json::from_str(&text);
        let read = read.ok();
        assert_eq!(read.as_ref().map(|p| p.entries.len()), Some(2));
        assert_eq!(read.and_then(|p| p.earlier), Some(41));
        let none: Result<EntriesView, _> =
            serde_json::from_str("{\"entries\":[],\"earlier\":null}");
        assert_eq!(none.ok().map(|p| p.earlier), Some(None));
    }
}

#[cfg(test)]
mod declared_tests {
    use serde_json::json;

    use super::{CutDeclared, MAX_DECLARED_LISTED, cut_declared};
    use crate::registry::DeclaredAccess;
    use crate::resources::ResourceKind;

    /// An old row with every kind of entry: the administrators' answer
    /// shows what the serving path keeps and nothing else.
    #[test]
    fn the_answer_shows_the_entries_the_serving_path_keeps() {
        let stored = json!({"resources": {
            "a_no_kind": {"access": "read"},
            "b_null_kind": {"kind": null, "access": "write"},
            "c_storage": {"kind": "storage", "access": "structure"},
            "d_unknown_kind": {"kind": "redis", "access": "read"},
            "e_bad_access": {"access": "root"},
            "f_not_an_object": 7}});
        let CutDeclared {
            access: shown,
            more,
        } = cut_declared(Some(DeclaredAccess::stored(&stored)));
        let shown = shown.expect("a Declaration");
        let kinds: Vec<(&str, ResourceKind)> = shown
            .resources
            .iter()
            .map(|(name, resource)| (name.as_str(), resource.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("a_no_kind", ResourceKind::Postgres),
                ("b_null_kind", ResourceKind::Postgres),
                ("c_storage", ResourceKind::Storage)
            ]
        );
        assert_eq!(more, 0);
    }

    #[test]
    fn a_version_without_a_declaration_shows_none_and_a_bare_one_shows_nothing() {
        let none = cut_declared(None);
        assert!(none.access.is_none());
        assert_eq!(none.more, 0);
        let CutDeclared {
            access: shown,
            more,
        } = cut_declared(Some(DeclaredAccess::stored(json!({}))));
        assert!(shown.expect("a Declaration").resources.is_empty());
        assert_eq!(more, 0);
    }

    /// "and N more" counts the readable entries past the cut, never an
    /// entry that is not shown anyway.
    #[test]
    fn more_counts_the_readable_entries_past_the_cut() {
        let mut resources = serde_json::Map::new();
        for n in 0..MAX_DECLARED_LISTED + 3 {
            resources.insert(format!("r{n:04}"), json!({"access": "read"}));
        }
        for n in 0..5 {
            resources.insert(format!("bad{n}"), json!(null));
        }
        let CutDeclared {
            access: shown,
            more,
        } = cut_declared(Some(DeclaredAccess::stored(
            json!({"resources": resources}),
        )));
        assert_eq!(
            shown.expect("a Declaration").resources.len(),
            MAX_DECLARED_LISTED
        );
        assert_eq!(more, 3);
    }
}
