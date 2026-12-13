//! The load of a bundle with no request (blackbox/CONTRACT.md, "A Version is
//! made only of a bundle that loads"): the one place it is done, for a
//! Version sent to the installation, the local run and `vibe check` alike.
//!
//! It is a run of the Application's engine process like a request's, with
//! the limits of a request, whose code is keyed `Code::Load`: the engine
//! runs the top level and looks for the handler, calls no handler, and ends
//! with `EngineEnd::Loaded`. There is no request in flight, so every host
//! call is refused `no-request` as at any load.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::app_logs::{Collected, Phase, UNCAUGHT_BYTES};
use crate::boundary::{
    self, Code, EngineEnd, EngineMessage, EngineRequest, LoadEnd, LoadLimit, LoadReason, NotLoaded,
    ProcessEnd, RequestBody as BoundaryBody, RequestHead, RequestMethod, SubmitError, VersionCode,
    VersionKey,
};
use crate::load::{LoadFuture, Loader, Loading, Refusal};
use crate::log;
use crate::registry::ApplicationName;
use crate::user::User;

use super::host::RequestProgram;
use super::{
    Facts, InFlight, LoanGuard, PrintedRecord, RequestRunner, UncaughtRecord, end_request,
};

/// How long after its own limit a load's end is waited for before it is
/// taken as ended at the time limit (the engine ends it at its limit).
const LOAD_BACKSTOP: Duration = Duration::from_secs(1);

log::record_type! {
    /// A bundle sent to be a Version did not load: no Version was made.
    VersionNotLoaded<'a> = "version-not-loaded", Info {
        application: &'a str,
        user: &'a str,
        reason: LoadReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<LoadLimit>,
    }
}

impl RequestRunner {
    /// Loads `bundle` of `application` once, for `sender`, with no request,
    /// within the limits of a request (the wait for an engine process and
    /// for the code to be given to it inside them).
    pub async fn load_bundle(
        &self,
        application: &ApplicationName,
        sender: &User,
        bundle: &str,
    ) -> Loading {
        let taken = tokio::time::Instant::now();
        // `request-time`, `request-cpu` and `request-memory` as they are set
        // at this moment (blackbox/CONTRACT.md, "Limits per request: The
        // limits").
        let set = self.current.now();
        let limit = taken
            .checked_add(set.request_time())
            .unwrap_or_else(tokio::time::Instant::now);
        let number = self.loads.fetch_add(1, Ordering::Relaxed);
        let key = VersionKey {
            application: application.clone(),
            version: Code::Load(number),
        };
        // The host adapter forces every load call to Activity::Ended.
        // These facts can never produce an admitted request.
        let facts = Facts {
            origin: crate::jobs::Origin::Load,
            request: Arc::from(format!("load-{number}")),
            // The adapter may outlive this borrow of the load's sender.
            user: sender.clone(),
            application: application.clone(),
            version: 0,
            declared: Arc::default(),
            content_length: None,
        };
        let in_flight = Arc::new(InFlight::new(facts, Arc::default()));
        let loading = self.load_in(&in_flight, key, bundle, limit, set).await;
        end_request(&in_flight);
        loading
    }

    async fn load_in(
        &self,
        in_flight: &Arc<InFlight>,
        key: VersionKey,
        bundle: &str,
        limit: tokio::time::Instant,
        set: crate::limits::LimitSet,
    ) -> Loading {
        let facts = &in_flight.facts;
        let collected = Arc::<Collected>::default();
        // The engine owns its wire copy of the sender and request id.
        let head = RequestHead {
            job: None,
            request: facts.request.to_string(),
            version: key.clone(),
            user_id: facts.user.id.clone(),
            groups: facts.user.groups.clone(),
            method: RequestMethod::Get,
            url: String::new(),
            headers: Vec::new(),
            has_body: false,
            content_length: None,
            limits: super::engine_limits(set),
        };
        let program: Arc<dyn boundary::Program> = Arc::new(RequestProgram::new(
            Arc::clone(in_flight),
            Arc::clone(&self.gateway),
            Arc::clone(&collected),
        ));
        // Ends the run in the engine if the load is given up before its end.
        let mut ends = LoanGuard::new(Arc::clone(&self.engine), facts.request.to_string());
        let mut request = EngineRequest {
            head,
            body: BoundaryBody::None,
        };
        let mut events = loop {
            let failure = match self.engine.run(request, Arc::clone(&program)).await {
                Ok(events) => break events,
                Err(failure) => failure,
            };
            match failure.reason {
                SubmitError::NotLoaded => {
                    let code = VersionCode {
                        key: key.clone(),
                        // Copied: the engine process is given its own copy
                        // of the code, once a load.
                        code: bundle.to_owned(),
                    };
                    if self.engine.load_version(code, limit).await.is_err() {
                        return Loading::Unavailable;
                    }
                    let remaining = limit.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        return Loading::Unavailable;
                    }
                    let mut again = failure.request;
                    again.head.limits.deadline = remaining;
                    request = again;
                }
                SubmitError::Busy | SubmitError::RetryAfter(_) | SubmitError::Stopped => {
                    return Loading::Unavailable;
                }
            }
        };
        let backstop = limit.checked_add(LOAD_BACKSTOP).unwrap_or(limit);
        loop {
            let event = match tokio::time::timeout_at(backstop, events.recv()).await {
                Ok(event) => event,
                Err(_) => {
                    return Self::refused(
                        facts,
                        &collected,
                        NotLoaded::NotFinished(LoadLimit::Time),
                    );
                }
            };
            let Some(event) = event else {
                // The engine process ended while it loaded.
                return Self::refused(facts, &collected, NotLoaded::NotFinished(LoadLimit::Fault));
            };
            if let EngineMessage::Ended(_) = event {
                // The engine ended the run itself: nothing is left to end.
                ends.running();
            }
            match event {
                EngineMessage::Given | EngineMessage::Uncaught { .. } => {}
                EngineMessage::Printed {
                    level,
                    message,
                    cut,
                    ..
                } => {
                    log::report(&PrintedRecord {
                        request: None,
                        application: &facts.application,
                        user: None,
                        level,
                        message: &message,
                        truncated: cut,
                    });
                    collected.printed(level, message, Phase::Loading);
                }
                EngineMessage::Ended(EngineEnd::Loaded(LoadEnd::Loaded)) => return Loading::Loaded,
                EngineMessage::Ended(EngineEnd::Loaded(LoadEnd::NotLoaded(not_loaded))) => {
                    return Self::refused(facts, &collected, not_loaded);
                }
                EngineMessage::Ended(EngineEnd::Stopped { .. }) => return Loading::Unavailable,
                EngineMessage::Ended(EngineEnd::ProcessEnded(ProcessEnd::Memory)) => {
                    return Self::refused(
                        facts,
                        &collected,
                        NotLoaded::NotFinished(LoadLimit::Memory),
                    );
                }
                EngineMessage::Ended(EngineEnd::ProcessEnded(ProcessEnd::Fault)) => {
                    return Self::refused(
                        facts,
                        &collected,
                        NotLoaded::NotFinished(LoadLimit::Fault),
                    );
                }
                EngineMessage::Ended(
                    EngineEnd::Failed | EngineEnd::Answered(_) | EngineEnd::Limit(_),
                ) => {
                    return Self::refused(
                        facts,
                        &collected,
                        NotLoaded::NotFinished(LoadLimit::Fault),
                    );
                }
            }
        }
    }

    /// The refusal of a load that ended with `not_loaded`, said in the log.
    fn refused(facts: &Facts, collected: &Collected, mut not_loaded: NotLoaded) -> Loading {
        if let NotLoaded::SyntaxError(thrown)
        | NotLoaded::Threw(thrown)
        | NotLoaded::NotDefined { thrown, .. } = &mut not_loaded
        {
            let cut = crate::boundary::cut_line(&mut thrown.error, UNCAUGHT_BYTES);
            log::report(&UncaughtRecord {
                request: None,
                application: &facts.application,
                user: facts.user.id.as_str(),
                error: &thrown.error,
                truncated: cut,
            });
        }
        log::report(&VersionNotLoaded {
            application: &facts.application,
            user: facts.user.id.as_str(),
            reason: not_loaded.reason(),
            limit: match &not_loaded {
                NotLoaded::NotFinished(limit) => Some(*limit),
                _ => None,
            },
        });
        Loading::Refused(Refusal {
            not_loaded,
            printed: collected.printed_lines(),
        })
    }
}

impl Loader for RequestRunner {
    fn load<'a>(
        &'a self,
        application: &'a ApplicationName,
        sender: &'a User,
        bundle: &'a str,
    ) -> LoadFuture<'a> {
        Box::pin(self.load_bundle(application, sender, bundle))
    }
}

/// The Request runner with a scripted engine (the seam the spec names): the
/// load's calls are decided by the program, not by what the engine process
/// says of them.
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use parking_lot::Mutex;
    use tokio::sync::{Semaphore, mpsc};

    use super::*;
    use crate::boundary::{
        Activity, BindingCall, CallDecision, CallHead, Engine, EngineEventReceiver, EngineFuture,
        FETCH_BINDING, FetchCall, LoadError, Program, SubmitFailure,
    };
    use crate::gateway::{
        Admit, Decision, FetchDecision, Gateway, Guard, NoRequestGateway, Refusal,
    };
    use crate::open::Open;
    use crate::user::UserId;

    /// An engine whose run of a load makes one `fetch` that it says is made
    /// while a request is in flight, keeps the answer, and ends the load.
    #[derive(Default)]
    struct Scripted {
        answers: Mutex<Vec<Open>>,
    }

    impl Engine for Scripted {
        fn load_version<'a>(
            &'a self,
            _code: VersionCode,
            _deadline: tokio::time::Instant,
        ) -> EngineFuture<'a, Result<(), LoadError>> {
            Box::pin(std::future::ready(Ok(())))
        }

        fn run<'a>(
            &'a self,
            request: EngineRequest,
            program: Arc<dyn Program>,
        ) -> EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>> {
            Box::pin(async move {
                let call = BindingCall {
                    head: CallHead {
                        request: request.head.request.clone(),
                        remaining: Duration::from_secs(1),
                        active: Activity::InFlight,
                        binding: FETCH_BINDING.to_owned(),
                        operation: FetchCall::Fetch.word().to_owned(),
                        decision: CallDecision::Size(2),
                    },
                    args: Open::default(),
                    permit: None,
                };
                let answered = program.invoke_said(call, Vec::new()).await;
                self.answers.lock().push(answered.answer.answer);
                let (sender, events) = mpsc::channel(1);
                sender
                    .try_send(EngineMessage::Ended(EngineEnd::Loaded(LoadEnd::Loaded)))
                    .expect("one event fits");
                Ok(events)
            })
        }

        fn end(&self, _request: String) {}

        fn stop(&self, _limit: Duration) -> EngineFuture<'_, bool> {
            Box::pin(std::future::ready(true))
        }
    }

    /// A gateway that keeps what each `fetch` was said to be and answers as
    /// the check's gateway does.
    #[derive(Default)]
    struct Seen {
        activities: Mutex<Vec<Activity>>,
    }

    impl Gateway for Seen {
        fn admit(&self, in_flight: &Arc<InFlight>, size: u64) -> Admit {
            NoRequestGateway.admit(in_flight, size)
        }

        fn operate(
            &self,
            in_flight: &Arc<InFlight>,
            activity: Activity,
            operation: crate::gateway::Command<'_>,
            args: Open,
            held: Guard,
            place: Option<crate::storage::Guard>,
        ) -> Decision {
            NoRequestGateway.operate(in_flight, activity, operation, args, held, place)
        }

        fn fetch(
            &self,
            in_flight: &Arc<InFlight>,
            activity: Activity,
            args: &Open,
        ) -> FetchDecision {
            self.activities.lock().push(activity);
            NoRequestGateway.fetch(in_flight, activity, args)
        }
    }

    #[tokio::test]
    async fn a_call_of_a_load_said_in_flight_is_decided_as_one_with_no_request() {
        let engine = Arc::new(Scripted::default());
        let seen = Arc::new(Seen::default());
        let gateway: Arc<dyn Gateway> = Arc::clone(&seen) as Arc<dyn Gateway>;
        let runner = RequestRunner {
            engine: Arc::clone(&engine) as Arc<dyn Engine>,
            current: crate::limits::Current::fixed(crate::limits::LimitSet::DEFAULTS),
            gateway,
            program_slots: Arc::new(Semaphore::new(1)),
            request_shares: crate::shares::Places::new(1),
            program_tasks: Mutex::new(Vec::new()),
            loads: std::sync::atomic::AtomicU64::new(0),
        };
        let application = ApplicationName::shaped("scripted").expect("a name");
        let sender = User::new(UserId::new("alice").expect("a user id"), Vec::new());
        let loading = runner.load_bundle(&application, &sender, "x").await;
        assert!(matches!(loading, Loading::Loaded), "{loading:?}");
        assert_eq!(*seen.activities.lock(), vec![Activity::Ended]);
        assert_eq!(
            *engine.answers.lock(),
            vec![Refusal::no_request().to_wire()],
            "the call is refused no-request"
        );
    }
}
