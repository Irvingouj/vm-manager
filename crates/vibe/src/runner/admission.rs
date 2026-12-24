//! Admission owns the identity and the exact Version and stop signal
//! returned by the registry. Only its two consuming paths prepare work.

use super::{Facts, InFlight, Incoming};
use crate::boundary::AskedSignal;
use crate::jobs::{CheckedDispatch, Deferral, Dispatch, Event, Start};
pub(crate) use crate::opening::{Denied, Foreground, Refusal};
use crate::opening::{Http, Opening, Pinned};
use crate::platform_db::PlatformDatabase;
use crate::registry::{ApplicationName, Registry, Serving, Stop};
use crate::request_id::RequestId;
use crate::resources::Resources;
use crate::user::User;
use std::sync::Arc;

pub(crate) struct Admission<'a> {
    pub id: &'a RequestId,
    pub registry: &'a Registry,
    pub resources: &'a Resources,
}

pub(crate) struct Admitted<'a> {
    id: &'a RequestId,
    source: Http,
    pinned: Pinned<'a>,
}

pub(crate) struct AdmittedJob<'a, 'd> {
    id: &'a RequestId,
    dispatch: CheckedDispatch<'a, 'd>,
}

impl<'a> Admission<'a> {
    fn opening(&self) -> Opening<'a> {
        Opening {
            registry: self.registry,
            resources: self.resources,
        }
    }

    pub(crate) async fn http(
        self,
        name: &ApplicationName,
        source: Foreground,
    ) -> Result<Admitted<'a>, Denied<Foreground>> {
        let crate::opening::HttpOpening { pinned, source } =
            self.opening().http(name, source).await?;
        Ok(Admitted {
            id: self.id,
            source,
            pinned,
        })
    }

    pub(crate) async fn job<'d>(
        self,
        source: Dispatch<'d>,
    ) -> Result<AdmittedJob<'a, 'd>, Denied<Dispatch<'d>>> {
        let dispatch = source.open(self.opening()).await?;
        Ok(AdmittedJob {
            id: self.id,
            dispatch,
        })
    }
}

pub(super) enum Invocation<'a> {
    Http {
        request: Incoming,
        asked: AskedSignal,
    },
    Job {
        event: Event,
        domain: &'a str,
    },
}

pub(crate) struct Prepared<'a> {
    pub(super) log_counts: Arc<crate::registry::LogCounts>,
    pub(super) in_flight: Arc<InFlight>,
    pub(super) serving: Arc<Serving>,
    pub(super) invocation: Invocation<'a>,
}

impl<'a> Prepared<'a> {
    fn new(pinned: Pinned<'_>, facts: Facts, invocation: Invocation<'a>) -> Self {
        let crate::opening::Version {
            serving,
            stop,
            log_counts,
        } = pinned.into_version();
        Self {
            log_counts,
            in_flight: Arc::new(InFlight::new(facts, stop)),
            serving,
            invocation,
        }
    }
}

impl Admitted<'_> {
    pub(crate) fn user(&self) -> &User {
        match &self.source {
            Http::Signed(opened) => opened.subject().user(),
            Http::Local(chosen) => &chosen.0,
        }
    }

    pub(crate) fn serving(&self) -> &Serving {
        self.pinned.serving()
    }

    pub(crate) fn stop(&self) -> &Arc<Stop> {
        self.pinned.stop()
    }

    pub(crate) fn prepare(self, request: Incoming, asked: AskedSignal) -> Prepared<'static> {
        let facts = match self.source {
            Http::Signed(opened) => {
                Facts::foreground(self.id.shared(), opened, request.stated_length)
            }
            Http::Local(chosen) => Facts::local(
                self.id.shared(),
                chosen,
                self.pinned.serving(),
                request.stated_length,
            ),
        };
        Prepared::new(self.pinned, facts, Invocation::Http { request, asked })
    }
}

pub(crate) enum NotStarted {
    Denied(Refusal),
    Obsolete,
    AuthorityEnded,
    Deferred(Deferral),
}

impl AdmittedJob<'_, '_> {
    pub(crate) async fn start<'a>(
        self,
        database: &PlatformDatabase,
        domain: &'a str,
    ) -> Result<Prepared<'a>, NotStarted> {
        match self.dispatch.begin(database, self.id).await {
            Start::Begun {
                event,
                user,
                pinned,
            } => {
                let facts = Facts::job(self.id.shared(), pinned.subject(user));
                Ok(Prepared::new(
                    pinned,
                    facts,
                    Invocation::Job { event, domain },
                ))
            }
            Start::Denied(reason) => Err(NotStarted::Denied(reason)),
            Start::Obsolete => Err(NotStarted::Obsolete),
            Start::AuthorityEnded => Err(NotStarted::AuthorityEnded),
            Start::Deferred(cause) => Err(NotStarted::Deferred(cause)),
        }
    }
}
