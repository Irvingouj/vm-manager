//! Admission owns the identity and the exact Version and stop signal
//! returned by the registry. Only its two consuming paths prepare work.

use std::sync::Arc;

use tokio_postgres::error::SqlState;

use super::{InFlight, Incoming};
use crate::app_logs::Collected;
use crate::boundary::AskedSignal;
use crate::gateway::Transactions;
use crate::jobs::{Authority, Deferral, Dispatch, Event, Origin, Start};
use crate::log;
use crate::platform_db::PlatformDatabase;
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, ForRequest, Kept, Registry, Serving, Stop};
use crate::request_id::RequestId;
use crate::resources::{Resources, read_back_deadline};
use crate::sign_in::ChosenTestUser;
use crate::user::User;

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
    Signed { user: User, authority: Authority },
    Local(ChosenTestUser),
}

impl Foreground {
    pub(crate) fn user(&self) -> &User {
        match self {
            Self::Signed { user, .. } => user,
            Self::Local(chosen) => &chosen.0,
        }
    }

    pub(crate) fn into_user(self) -> User {
        match self {
            Self::Signed { user, .. } => user,
            Self::Local(chosen) => chosen.0,
        }
    }
}

pub(crate) struct Admission<'a> {
    pub id: &'a RequestId,
    pub registry: &'a Registry,
    pub resources: &'a Resources,
}

pub(crate) struct Denied<S> {
    pub reason: Refusal,
    pub source: S,
}

pub(crate) struct Admitted<'a, S> {
    id: &'a RequestId,
    source: S,
    pinned: Pinned,
}

struct Pinned {
    serving: Arc<Serving>,
    stop: Arc<Stop>,
}

impl<'a> Admission<'a> {
    pub(crate) async fn http(
        self,
        name: &ApplicationName,
        source: Foreground,
    ) -> Result<Admitted<'a, Foreground>, Denied<Foreground>> {
        let access = match &source {
            Foreground::Signed { user, .. } => Access::Shared(user),
            Foreground::Local(_) => Access::Local,
        };
        match self.pin(name, access).await {
            Ok(pinned) => Ok(Admitted {
                id: self.id,
                source,
                pinned,
            }),
            Err(reason) => Err(Denied { reason, source }),
        }
    }

    pub(crate) async fn job<'d>(
        self,
        source: Dispatch<'d>,
    ) -> Result<Admitted<'a, Dispatch<'d>>, Denied<Dispatch<'d>>> {
        match self
            .pin(source.application(), Access::Shared(source.user()))
            .await
        {
            Ok(pinned) => Ok(Admitted {
                id: self.id,
                source,
                pinned,
            }),
            Err(reason) => Err(Denied { reason, source }),
        }
    }

    async fn lookup(
        &self,
        name: &ApplicationName,
        deadline: &mut Option<tokio::time::Instant>,
    ) -> ForRequest {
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

    async fn pin(&self, name: &ApplicationName, access: Access<'_>) -> Result<Pinned, Refusal> {
        // All read-backs share one deadline, starting with the first.
        let mut deadline = None;
        let (kept, stop) = match self.lookup(name, &mut deadline).await {
            ForRequest::Known { kept, stop } => (kept, stop),
            ForRequest::NotKnown => return Err(Refusal::Unknown),
            ForRequest::NoSuchApplication => return Err(Refusal::Missing),
        };
        let reach = match access {
            Access::Shared(user) => kept.opens(user, &self.registry.membership()),
            Access::Local => Reach::In,
        };
        let serving = authorize(&kept, reach)?;
        drop(kept);
        if self.resources.any_grants_unknown() {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            for declared in serving.declared.resources.keys() {
                if let Some(resource) = self.resources.get(declared)
                    && !resource.grants_known()
                {
                    self.resources.read_back(&resource, until).await;
                }
            }
        }
        Ok(Pinned { serving, stop })
    }
}

/// Only someone with access learns that an Application is disabled
/// or that no Version serves.
fn authorize(kept: &Kept, reach: Reach) -> Result<Arc<Serving>, Refusal> {
    match reach {
        Reach::Unknown => Err(Refusal::Unknown),
        Reach::Out => Err(Refusal::NotShared),
        Reach::In if kept.disabled() => Err(Refusal::Disabled),
        Reach::In => kept.serving().map(Arc::clone).ok_or(Refusal::Missing),
    }
}

/// Only an HTTP request can carry a body and its first-read signal.
pub(super) enum Invocation<'a> {
    Http {
        request: Incoming,
        asked: AskedSignal,
        authority: Option<Authority>,
    },
    Job {
        event: Event,
        domain: &'a str,
    },
}

pub(crate) struct Prepared<'a> {
    pub(super) in_flight: Arc<InFlight>,
    pub(super) serving: Arc<Serving>,
    pub(super) invocation: Invocation<'a>,
}

impl Prepared<'_> {
    /// Ingress retains the facts and stream lifetime through presentation.
    pub(crate) fn in_flight(&self) -> &Arc<InFlight> {
        &self.in_flight
    }
}

impl Admitted<'_, Foreground> {
    pub(crate) fn user(&self) -> &User {
        self.source.user()
    }

    pub(crate) fn serving(&self) -> &Serving {
        &self.pinned.serving
    }

    pub(crate) fn stop(&self) -> &Arc<Stop> {
        &self.pinned.stop
    }

    pub(crate) fn prepare(self, request: Incoming, asked: AskedSignal) -> Prepared<'static> {
        let (user, authority) = match self.source {
            Foreground::Signed { user, authority } => (user, Some(authority)),
            Foreground::Local(chosen) => (chosen.0, None),
        };
        self.pinned.prepare(
            self.id,
            user,
            Invocation::Http {
                request,
                asked,
                authority,
            },
        )
    }
}

pub(crate) enum NotStarted {
    Undeclared,
    Obsolete,
    AuthorityEnded,
    Deferred(Deferral),
}

impl Admitted<'_, Dispatch<'_>> {
    pub(crate) async fn start<'a>(
        self,
        database: &PlatformDatabase,
        domain: &'a str,
    ) -> Result<Prepared<'a>, NotStarted> {
        if !self
            .pinned
            .serving
            .declared
            .jobs
            .contains(self.source.name())
        {
            return Err(NotStarted::Undeclared);
        }
        match self.source.begin(database, self.id).await {
            Start::Begun { event, user } => {
                Ok(self
                    .pinned
                    .prepare(self.id, user, Invocation::Job { event, domain }))
            }
            Start::Obsolete => Err(NotStarted::Obsolete),
            Start::AuthorityEnded => Err(NotStarted::AuthorityEnded),
            Start::Deferred(cause) => Err(NotStarted::Deferred(cause)),
        }
    }
}

impl Pinned {
    fn prepare<'a>(self, id: &RequestId, user: User, invocation: Invocation<'a>) -> Prepared<'a> {
        let Self { serving, stop } = self;
        let (origin, content_length) = match &invocation {
            Invocation::Http {
                request, authority, ..
            } => (
                authority.map_or(Origin::Local, Origin::Foreground),
                request.stated_length,
            ),
            Invocation::Job { .. } => (Origin::Job, None),
        };
        let in_flight = Arc::new(InFlight {
            origin,
            request: id.shared(),
            user,
            // Share the name with the pinned Version.
            application: serving.application.clone(),
            version: serving.version,
            declared: Arc::clone(&serving.declared),
            transactions: Transactions::default(),
            collected: Collected::default(),
            bodies: Arc::new(crate::storage::bodies::Bodies::default()),
            calls: Arc::new(crate::gateway::RequestCalls),
            content_length,
            streams: std::sync::OnceLock::new(),
            stop,
            fetches: crate::outbound::Turns::default(),
            ends: std::sync::OnceLock::new(),
        });
        Prepared {
            in_flight,
            serving,
            invocation,
        }
    }
}
