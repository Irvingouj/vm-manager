//! The selected Version and User stay fixed. The state of calls and
//! transactions belongs to this execution and ends with it.

use std::sync::{Arc, OnceLock};

use crate::app_logs::{Collected, Observation};
use crate::body_streams::BodyStreams;
use crate::gateway::{RequestCalls, Transactions};
use crate::jobs::Origin;
use crate::outbound::Turns;
use crate::registry::{ApplicationName, Declared, Stop};
use crate::storage::bodies::Bodies;
use crate::user::User;

/// The Trusted context and declared input length. A load carries its
/// sender for attribution and has no authority to act for a request.
pub(crate) struct Facts {
    pub origin: Origin,
    pub request: Arc<str>,
    pub user: User,
    pub application: ApplicationName,
    pub version: u64,
    pub declared: Arc<Declared>,
    pub content_length: Option<u64>,
}

pub struct InFlight {
    pub(crate) facts: Facts,
    pub(crate) transactions: Transactions,
    pub(crate) bodies: Arc<Bodies>,
    pub(crate) calls: RequestCalls,
    pub(crate) fetches: Turns,
    pub(crate) stop: Arc<Stop>,
    pub(super) collected: Arc<Collected>,
    /// The program's side of the request's streams. The engine has
    /// stand-ins for the streams it reads.
    pub(crate) streams: OnceLock<Arc<BodyStreams>>,
    /// Set from the engine's remaining time on the first call or body read.
    pub(crate) ends: OnceLock<tokio::time::Instant>,
}

/// Ingress can finish the response without holding the execution's
/// authorization, transactions, calls or body table.
pub(crate) struct Presentation {
    pub observation: Observation,
    pub stop: Arc<Stop>,
    pub content_length: Option<u64>,
}

impl InFlight {
    pub(super) fn new(facts: Facts, stop: Arc<Stop>) -> Self {
        Self {
            facts,
            transactions: Transactions::default(),
            collected: Arc::default(),
            bodies: Arc::default(),
            calls: RequestCalls,
            streams: OnceLock::new(),
            stop,
            fetches: Turns::default(),
            ends: OnceLock::new(),
        }
    }

    pub(super) fn presentation(&self) -> Presentation {
        let facts = &self.facts;
        Presentation {
            observation: Observation {
                request: Arc::clone(&facts.request),
                // The request record owns this bounded copy after code
                // exits. The Application's name shares its Arc.
                user: facts.user.id.clone(),
                application: facts.application.clone(),
                version: facts.version,
                collected: Arc::clone(&self.collected),
            },
            stop: Arc::clone(&self.stop),
            content_length: facts.content_length,
        }
    }
}

impl std::fmt::Debug for InFlight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlight")
            .field("request", &self.facts.request)
            .field("user", &self.facts.user)
            .field("application", &self.facts.application)
            .field("version", &self.facts.version)
            .field("declared", &self.facts.declared)
            .finish_non_exhaustive()
    }
}
