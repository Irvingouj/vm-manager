//! The selected Version and User stay fixed. The state of calls and
//! transactions belongs to this execution and ends with it.

use std::sync::{Arc, OnceLock};

use super::{Activity, RequestCalls, Transactions};
use crate::body_streams::BodyStreams;
use crate::executor::{Cancelled, GiveUp};
use crate::jobs::Origin;
use crate::outbound::Turns;
use crate::registry::{ApplicationName, Declared, Stop};
use crate::storage::bodies::{Bodies, EndSignal, Held};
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
    pub(super) transactions: Transactions,
    pub(super) bodies: Arc<Bodies>,
    pub(super) calls: RequestCalls,
    pub(super) fetches: Turns,
    pub(crate) stop: Arc<Stop>,
    /// The program's side of the request's streams. The engine has
    /// stand-ins for the streams it reads.
    streams: OnceLock<Arc<BodyStreams>>,
    /// Set from the engine's remaining time on the first call or body read.
    ends: OnceLock<tokio::time::Instant>,
}

impl InFlight {
    pub(crate) fn new(facts: Facts, stop: Arc<Stop>) -> Self {
        Self {
            facts,
            transactions: Transactions::default(),
            bodies: Arc::default(),
            calls: RequestCalls,
            streams: OnceLock::new(),
            stop,
            fetches: Turns::default(),
            ends: OnceLock::new(),
        }
    }

    pub(crate) fn attach_streams(&self, streams: Arc<BodyStreams>) {
        drop(self.streams.set(streams));
    }

    pub(crate) fn streams(&self) -> Option<&Arc<BodyStreams>> {
        self.streams.get()
    }

    pub(crate) fn set_deadline(&self, remaining: std::time::Duration) {
        self.ends.get_or_init(|| {
            let now = tokio::time::Instant::now();
            now.checked_add(remaining).unwrap_or(now)
        });
    }

    pub(super) fn deadline(&self) -> Option<tokio::time::Instant> {
        self.ends.get().copied()
    }

    pub(crate) fn retain_length_for_engine(&self, stream: u64) {
        self.bodies.retain_length_for_engine(stream);
    }

    pub(crate) fn take_for_sending(&self, stream: u64) -> Option<Held> {
        self.bodies.take_for_sending(stream)
    }

    pub(crate) fn end_puts(&self) {
        self.bodies.end_puts();
    }

    /// A disable can close the transactions before the engine reports its end.
    pub(crate) fn end_transactions(&self) {
        self.transactions.end();
    }

    pub(crate) fn end(&self, response_stream: Option<u64>) {
        self.end_transactions();
        self.bodies.end();
        if let Some(streams) = self.streams() {
            streams.end_except(response_stream);
        }
    }

    pub(crate) fn request_end(&self, activity: Activity) -> RequestEnd<'_> {
        match activity {
            Activity::InFlight => RequestEnd::Active {
                stop: &self.stop,
                signal: self.bodies.end_signal(),
            },
            Activity::Ended => RequestEnd::Inactive,
        }
    }
}

/// Waiting for cancellation borrows just the two signals. Calls outside a
/// request have no such signals and must still finish their refusal and audit.
#[derive(Clone, Copy)]
pub(crate) enum RequestEnd<'a> {
    Active {
        stop: &'a Stop,
        signal: EndSignal<'a>,
    },
    Inactive,
}

impl RequestEnd<'_> {
    pub(super) fn has_ended(self) -> bool {
        match self {
            Self::Active { stop, signal } => stop.is_stopped() || signal.is_ended(),
            Self::Inactive => false,
        }
    }
}

impl GiveUp for RequestEnd<'_> {
    fn given_up(&self) -> impl Future<Output = Cancelled> + Send {
        let end = *self;
        async move {
            let Self::Active { stop, signal } = end else {
                return std::future::pending().await;
            };
            tokio::select! {
                biased;
                () = stop.stopped() => Cancelled::ApplicationDisabled,
                () = signal.ended() => ended_reason(stop),
            }
        }
    }
}

pub(super) fn ended_why(stop: &Stop) -> &'static str {
    ended_reason(stop).word()
}

pub(super) fn ended_reason(stop: &Stop) -> Cancelled {
    if stop.is_stopped() {
        Cancelled::ApplicationDisabled
    } else {
        Cancelled::RequestEnded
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
