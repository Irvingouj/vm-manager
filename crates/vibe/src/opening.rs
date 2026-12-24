//! Who may open a serving Version. Only a signed-in HTTP request can
//! produce the evidence the Gateway needs to enqueue a Job.
use std::sync::Arc;
use tokio_postgres::error::SqlState;

use crate::log;
use crate::oidc::Browser;
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, ForRequest, Known, Registry, Serving, Stop};
use crate::resources::{Resources, read_back_deadline};
use crate::serving::{Selection, Subject};
use crate::sign_in::{ChosenTestUser, StandIn};
use crate::user::User;

#[derive(Clone, Copy)]
pub(crate) enum Refusal {
    Missing,
    Unknown,
    NotShared,
    Disabled,
}

enum Access<'a> {
    Shared(&'a User),
    Local,
}

pub(crate) enum Foreground {
    Browser(Browser),
    StandIn(StandIn),
    Local(ChosenTestUser),
}

impl Foreground {
    pub(crate) fn user(&self) -> &User {
        match self {
            Self::Browser(browser) => browser.user(),
            Self::StandIn(stated) => stated.user(),
            Self::Local(chosen) => &chosen.0,
        }
    }
}

pub(crate) struct Denied<S> {
    pub reason: Refusal,
    pub source: S,
}

pub(crate) struct HttpOpening<'a> {
    pub source: Http,
    pub pinned: Pinned<'a>,
}

pub(crate) struct Version {
    pub log_counts: Arc<crate::registry::LogCounts>,
    pub serving: Arc<Serving>,
    pub stop: Arc<Stop>,
}

pub(crate) enum Http {
    Signed(Opened),
    Local(ChosenTestUser),
}

pub(crate) enum BrowserBinding {
    Session(i64),
    StandIn,
}

/// Keep the binding and the actual Version's declaration inseparable.
/// The Gateway may borrow this proof but cannot replace its subject.
pub(crate) struct Opened {
    subject: Subject,
    binding: BrowserBinding,
    stop: Arc<Stop>,
}

impl Opened {
    pub(crate) fn stop(&self) -> &Arc<Stop> {
        &self.stop
    }

    pub(crate) fn into_subject(self) -> Subject {
        self.subject
    }

    pub(crate) fn subject(&self) -> &Subject {
        &self.subject
    }

    pub(crate) fn binding(&self) -> &BrowserBinding {
        &self.binding
    }
}

pub(crate) struct Opening<'a> {
    pub registry: &'a Registry,
    pub resources: &'a Resources,
}

pub(crate) struct Pinned<'a> {
    log_counts: Arc<crate::registry::LogCounts>,
    registry: &'a Registry,
    selection: Selection<'a>,
    stop: Arc<Stop>,
}

impl Pinned<'_> {
    pub(crate) fn serving(&self) -> &Serving {
        self.selection.serving()
    }

    pub(crate) fn subject(&self, user: User) -> Subject {
        self.selection.subject(user)
    }

    pub(crate) fn stop(&self) -> &Arc<Stop> {
        &self.stop
    }

    pub(crate) fn into_version(self) -> Version {
        Version {
            log_counts: self.log_counts,
            serving: self.selection.into_serving(),
            stop: self.stop,
        }
    }

    pub(crate) fn current(&self, user: &User) -> Result<Arc<Serving>, Refusal> {
        current(
            self.registry,
            &self.serving().application,
            user,
            Some(&self.stop),
        )
    }
}

/// A disable fires the original stop permanently. Re-enabling the same
/// Version must never restore an earlier request's authority.
pub(crate) fn current(
    registry: &Registry,
    name: &ApplicationName,
    user: &User,
    original: Option<&Arc<Stop>>,
) -> Result<Arc<Serving>, Refusal> {
    let (kept, stop) = match registry.find_for_request(name) {
        ForRequest::Known { kept, stop } => (kept, stop),
        ForRequest::NoSuchApplication => return Err(Refusal::Missing),
        ForRequest::NotKnown => return Err(Refusal::Unknown),
    };
    let serving = authorize(&kept, kept.entry().opens(user, &registry.membership()))?;
    if original.is_some_and(|previous| !Arc::ptr_eq(previous, &stop)) || stop.is_stopped() {
        return Err(Refusal::Disabled);
    }
    Ok(serving.into_serving())
}

impl<'a> Opening<'a> {
    pub(crate) async fn http(
        &self,
        name: &ApplicationName,
        source: Foreground,
    ) -> Result<HttpOpening<'a>, Denied<Foreground>> {
        if let Foreground::Browser(browser) = &source
            && browser.application() != name
        {
            return Err(Denied {
                reason: Refusal::Missing,
                source,
            });
        }
        let access = match &source {
            Foreground::Browser(_) | Foreground::StandIn(_) => Access::Shared(source.user()),
            Foreground::Local(_) => Access::Local,
        };
        let pinned = match self.pin(name, access).await {
            Ok(pinned) => pinned,
            Err(reason) => return Err(Denied { reason, source }),
        };
        let (user, binding) = match source {
            Foreground::Browser(browser) => {
                let signed = browser.into_session();
                (signed.user, BrowserBinding::Session(signed.session))
            }
            Foreground::StandIn(stated) => (stated.into_user(), BrowserBinding::StandIn),
            Foreground::Local(chosen) => {
                return Ok(HttpOpening {
                    pinned,
                    source: Http::Local(chosen),
                });
            }
        };
        let subject = pinned.subject(user);
        let stop = Arc::clone(&pinned.stop);
        Ok(HttpOpening {
            pinned,
            source: Http::Signed(Opened {
                subject,
                binding,
                stop,
            }),
        })
    }

    pub(crate) async fn job(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<Pinned<'a>, Refusal> {
        self.pin(name, Access::Shared(user)).await
    }

    async fn lookup(
        &self,
        name: &ApplicationName,
        deadline: &mut Option<tokio::time::Instant>,
    ) -> ForRequest<'a> {
        let first = self.registry.find_for_request(name);
        if !matches!(first, ForRequest::NotKnown) {
            return first;
        }
        let until = *deadline.get_or_insert_with(read_back_deadline);
        match self.registry.read_back(name, until).await {
            Ok(_) => self.registry.find_for_request(name),
            Err(error) => {
                // A write still in progress can be read back next time.
                if error.code() != Some(&SqlState::LOCK_NOT_AVAILABLE) {
                    log::report(&crate::platform_db::PlatformDatabaseFailed {
                        error: error.to_string(),
                    });
                }
                first
            }
        }
    }

    async fn pin(&self, name: &ApplicationName, access: Access<'_>) -> Result<Pinned<'a>, Refusal> {
        // All read-backs share one deadline, starting with the first.
        let mut deadline = None;
        let (kept, stop) = match self.lookup(name, &mut deadline).await {
            ForRequest::Known { kept, stop } => (kept, stop),
            ForRequest::NotKnown => return Err(Refusal::Unknown),
            ForRequest::NoSuchApplication => return Err(Refusal::Missing),
        };
        let reach = match access {
            Access::Shared(user) => kept.entry().opens(user, &self.registry.membership()),
            Access::Local => Reach::In,
        };
        let selection = authorize(&kept, reach)?;
        let selection = match access {
            Access::Shared(_) => selection,
            Access::Local => selection.local(),
        };
        let log_counts = kept.into_log_counts().ok_or(Refusal::Unknown)?;
        if self.resources.any_grants_unknown() {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            for declared in selection.serving().declared.resources.keys() {
                if let Some(resource) = self.resources.get(declared)
                    && !resource.grants_known()
                {
                    self.resources.read_back(&resource, until).await;
                }
            }
        }
        Ok(Pinned {
            log_counts,
            registry: self.registry,
            selection,
            stop,
        })
    }
}

/// Only someone with access learns that an Application is disabled
/// or that no Version serves.
fn authorize<'a>(kept: &Known<'a>, reach: Reach) -> Result<Selection<'a>, Refusal> {
    match reach {
        Reach::Unknown => Err(Refusal::Unknown),
        Reach::Out => Err(Refusal::NotShared),
        Reach::In if kept.entry().disabled() => Err(Refusal::Disabled),
        Reach::In => kept.select().ok_or(Refusal::Missing),
    }
}
