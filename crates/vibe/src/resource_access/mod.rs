//! A Resource is visible to every signed-in User. Its Grants decide what
//! they can do. Each request shares one deadline for reading unknown Grants.

mod pull;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use authz::AccessLevel;
use tokio::time::Instant;

use crate::log;
use crate::platform_db::DbError;
use crate::platform_groups::Membership;
use crate::resource_name::ResourceName;
use crate::resources::{self, GrantEntry, GrantsPage, ReadBack, Resource, Resources};
use crate::user::User;
use crate::who::{Named, People};

pub(crate) use pull::{PullProblem, Structure};

log::record_type! {
    /// The Operation log's entry of a structure pull could not be completed.
    OperationLogUnwritten<'a> = "operation-log-unwritten", Error {
        resource: &'a ResourceName,
        error: String,
    }
}

/// A Resource's current visibility. No Grant still shows the Resource.
pub(crate) struct Discovery {
    pub resource: Arc<Resource>,
    pub level: Option<AccessLevel>,
}

/// An Application page can show a missing Resource or unknown Grants
/// alongside other declarations. A listing must fail on unknown Grants.
pub(crate) enum Seen {
    Missing,
    Unknown,
    Known(Discovery),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadProblem {
    #[error("no such Resource")]
    Missing,
    #[error("Grants unknown on {0}")]
    Unknown(ResourceName),
    #[error(transparent)]
    Database(#[from] DbError),
}

fn unknown(resource: &Resource) -> ReadProblem {
    // The refusal outlives the lookup.
    ReadProblem::Unknown(resource.name.clone())
}

/// Decide once under the Grant lock. The caller keeps either just the
/// level, or the level and the holder for the Operation log.
fn held<T>(
    resource: &Resource,
    user: &User,
    groups: &[&str],
    membership: &Membership,
    keep: impl FnOnce(authz::Held<'_>) -> T,
) -> Result<Option<T>, ReadProblem> {
    resource
        .with_grants(
            user.id.as_str(),
            groups,
            membership,
            |grants, platform_groups| {
                authz::held(
                    authz::Whom {
                        user: user.id.as_str(),
                        groups,
                        platform_groups,
                    },
                    grants,
                )
                .map(keep)
            },
        )
        .ok_or_else(|| unknown(resource))
}

fn discover(
    resource: Arc<Resource>,
    user: &User,
    groups: &[&str],
    membership: &Membership,
) -> Result<Discovery, ReadProblem> {
    let level = held(&resource, user, groups, membership, |held| held.level)?;
    Ok(Discovery { resource, level })
}

pub(crate) struct Inspection {
    pub resource: Arc<Resource>,
    pub grants: GrantsPage,
    pub people: People,
}

pub(crate) struct Listing<'a> {
    resources: &'a Resources,
    remaining: std::vec::IntoIter<Arc<Resource>>,
    deadline: Instant,
}

impl Listing<'_> {
    pub(crate) fn has_more(&self) -> bool {
        self.remaining.len() > 0
    }

    /// Stop as soon as the caller has enough for the page. A later
    /// Resource must neither cost a query nor fail the current page.
    async fn next(&mut self) -> Result<Option<Arc<Resource>>, ReadProblem> {
        for resource in self.remaining.by_ref() {
            match self.resources.read_back(&resource, self.deadline).await {
                ReadBack::Known => return Ok(Some(resource)),
                ReadBack::Removed => continue,
                ReadBack::Unknown => return Err(unknown(&resource)),
            }
        }
        Ok(None)
    }

    pub(crate) async fn inspect_next(
        &mut self,
        limit: usize,
    ) -> Result<Option<Inspection>, ReadProblem> {
        let Some(resource) = self.next().await? else {
            return Ok(None);
        };
        self.resources.inspect(resource, limit).await.map(Some)
    }
}

pub(crate) struct Holding {
    pub resource: Arc<Resource>,
    pub entry: GrantEntry,
}

impl Resources {
    pub(crate) fn listing(&self, after: Option<&str>) -> Listing<'_> {
        let mut remaining = self.list();
        if let Some(after) = after {
            remaining.retain(|resource| resource.name.as_str() > after);
        }
        Listing {
            resources: self,
            remaining: remaining.into_iter(),
            deadline: resources::read_back_deadline(),
        }
    }

    async fn known(&self, name: &ResourceName) -> Result<Arc<Resource>, ReadProblem> {
        let resource = self.find(name).await?.ok_or(ReadProblem::Missing)?;
        match self
            .read_back(&resource, resources::read_back_deadline())
            .await
        {
            ReadBack::Known => Ok(resource),
            ReadBack::Removed => Err(ReadProblem::Missing),
            ReadBack::Unknown => Err(unknown(&resource)),
        }
    }

    pub(crate) async fn visible(&self, user: &User) -> Result<Vec<Discovery>, ReadProblem> {
        let mut listing = self.listing(None);
        let mut known = Vec::with_capacity(listing.remaining.len());
        while let Some(resource) = listing.next().await? {
            known.push(resource);
        }
        // Take membership only after the batch of read-backs finishes.
        let groups = user.group_names();
        let membership = self.membership();
        known
            .into_iter()
            .map(|resource| discover(resource, user, &groups, &membership))
            .collect()
    }

    pub(crate) async fn visible_one(
        &self,
        user: &User,
        name: &ResourceName,
    ) -> Result<Discovery, ReadProblem> {
        let resource = self.known(name).await?;
        discover(resource, user, &user.group_names(), &self.membership())
    }

    /// After an asynchronous report read, decide again without waiting.
    /// A replacement Resource with the same name grants no access to
    /// observations of the removed Resource. Unknown Grants hide details.
    pub(crate) fn may_see_structure(&self, user: &User, name: &ResourceName, id: i64) -> bool {
        self.get(name.as_str()).is_some_and(|resource| {
            resource.id() == id
                && matches!(
                    held(
                        &resource,
                        user,
                        &user.group_names(),
                        &self.membership(),
                        |_| ()
                    ),
                    Ok(Some(()))
                )
        })
    }

    pub(crate) async fn seen<'n>(
        &self,
        user: &User,
        names: BTreeSet<&'n str>,
    ) -> BTreeMap<&'n str, Seen> {
        let groups = user.group_names();
        let deadline = resources::read_back_deadline();
        let mut seen = BTreeMap::new();
        for name in names {
            let Some(resource) = self.get(name) else {
                seen.insert(name, Seen::Missing);
                continue;
            };
            if !resource.grants_known() {
                self.read_back(&resource, deadline).await;
            }
            let access = match discover(resource, user, &groups, &self.membership()) {
                Ok(known) => Seen::Known(known),
                Err(_) => Seen::Unknown,
            };
            seen.insert(name, access);
        }
        seen
    }

    pub(crate) async fn inspect_one(&self, name: &ResourceName) -> Result<Inspection, ReadProblem> {
        let resource = self.known(name).await?;
        self.inspect(resource, resources::MAX_GRANTS).await
    }

    async fn inspect(
        &self,
        resource: Arc<Resource>,
        limit: usize,
    ) -> Result<Inspection, ReadProblem> {
        let grants = resource
            .grants_page(limit)
            .ok_or_else(|| unknown(&resource))?;
        let people = self
            .people(grants.entries.iter().map(|entry| &entry.holder))
            .await?;
        Ok(Inspection {
            resource,
            grants,
            people,
        })
    }

    pub(crate) async fn held_by(&self, holder: &Named) -> Result<Vec<Holding>, ReadProblem> {
        let mut listing = self.listing(None);
        let mut held = Vec::new();
        while let Some(resource) = listing.next().await? {
            if let Some(entry) = resource
                .grant_named(holder)
                .ok_or_else(|| unknown(&resource))?
            {
                held.push(Holding { resource, entry });
            }
        }
        Ok(held)
    }
}
