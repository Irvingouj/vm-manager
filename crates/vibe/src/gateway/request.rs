//! The selected Version and User stay fixed. The state of calls and
//! transactions belongs to this execution and ends with it.

use std::sync::{Arc, OnceLock};

use super::{Activity, RequestCalls, Transactions};
use crate::body_streams::BodyStreams;
use crate::executor::{Cancelled, GiveUp};
use crate::opening::Opened;
use crate::outbound::Turns;
use crate::registry::{ApplicationName, Declared, Serving, Stop};
use crate::sent::ResponseStream;
use crate::serving::Subject;
use crate::sign_in::ChosenTestUser;
use crate::storage::bodies::{Bodies, EndSignal};
use crate::user::User;

/// The Trusted context and declared input length. A load carries its
/// sender for attribution and has no authority to act for a request.
pub(crate) struct Facts {
    origin: Origin,
    pub request: Arc<str>,
    pub content_length: Option<u64>,
}

pub(super) enum Origin {
    Foreground(Arc<Opened>),
    WithoutJobs(Subject),
    Job(Subject),
    Load(Subject),
    Local(Subject),
}

impl Facts {
    pub(crate) fn local(
        request: Arc<str>,
        chosen: ChosenTestUser,
        serving: &Serving,
        content_length: Option<u64>,
    ) -> Self {
        Self {
            request,
            content_length,
            origin: Origin::Local(Subject::local(chosen.0, serving)),
        }
    }

    pub(crate) fn load(request: Arc<str>, sender: &User, application: &ApplicationName) -> Self {
        let subject = Subject::load(sender, application);
        Self {
            request,
            origin: Origin::Load(subject),
            content_length: None,
        }
    }

    pub(crate) fn job(request: Arc<str>, subject: Subject) -> Self {
        Self {
            request,
            origin: Origin::Job(subject),
            content_length: None,
        }
    }

    pub(crate) fn foreground(
        request: Arc<str>,
        opened: Opened,
        content_length: Option<u64>,
    ) -> Self {
        // Allocate a shared proof only for a handler that declares Jobs.
        // Its enqueue can outlive the handler without keeping the request's
        // streams and transactions, or copying the User and Groups.
        let origin = if opened.subject().declared().jobs.is_empty() {
            Origin::WithoutJobs(opened.into_subject())
        } else {
            Origin::Foreground(Arc::new(opened))
        };
        Self {
            request,
            content_length,
            origin,
        }
    }

    pub(super) fn origin(&self) -> &Origin {
        &self.origin
    }

    pub(super) fn subject(&self) -> &Subject {
        match &self.origin {
            Origin::Foreground(opened) => opened.subject(),
            Origin::WithoutJobs(subject)
            | Origin::Job(subject)
            | Origin::Local(subject)
            | Origin::Load(subject) => subject,
        }
    }

    pub(crate) fn user(&self) -> &User {
        self.subject().user()
    }

    pub(crate) fn application(&self) -> &ApplicationName {
        self.subject().application()
    }

    pub(super) fn private_files(
        &self,
        actor: authz::Actor,
    ) -> crate::storage::directory::Namespace {
        let user = match actor {
            authz::Actor::Application => None,
            authz::Actor::User => Some(&self.user().id),
        };
        crate::storage::directory::Namespace::new(
            self.application(),
            self.declared()
                .application_id
                .filter(|_| self.declared().private_by_id),
            user,
        )
    }

    pub(crate) fn version(&self) -> u64 {
        self.subject().version()
    }

    pub(crate) fn application_id(&self) -> Option<i64> {
        self.declared().application_id
    }

    pub(super) fn declared(&self) -> &Declared {
        self.subject().declared()
    }

    pub(crate) fn is_load(&self) -> bool {
        matches!(self.origin, Origin::Load(_))
    }

    pub(crate) fn is_job(&self) -> bool {
        matches!(self.origin, Origin::Job(_))
    }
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

    pub(crate) fn take_for_sending(&self, stream: u64) -> Option<ResponseStream> {
        ResponseStream::take(
            self.streams()?,
            stream,
            &self.bodies,
            self.facts.content_length,
        )
    }

    pub(crate) fn end_puts(&self) {
        self.bodies.end_puts();
    }

    /// A disable can close the transactions before the engine reports its end.
    pub(crate) fn end_transactions(&self) {
        self.transactions.end();
    }

    pub(crate) fn end(&self) {
        self.end_transactions();
        self.bodies.end();
        if let Some(streams) = self.streams() {
            streams.end();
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
            .field("user", self.facts.user())
            .field("application", self.facts.application())
            .field("version", &self.facts.version())
            .field("declared", self.facts.declared())
            .finish_non_exhaustive()
    }
}
