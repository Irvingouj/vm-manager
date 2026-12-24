//! Drive the request task by hand so that an event, a stop and a timer can
//! all be ready on the same poll. Only the engine is scripted.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{Instant, advance, timeout};

use crate::boundary::{
    Code, EndLimit, Engine, EngineEnd, EngineEventReceiver, EngineEventSender, EngineFuture,
    EngineMessage, EngineRequest, LoadError, Program, RequestBody, RequestHead, RequestMethod,
    SubmitError, SubmitFailure, VersionCode, VersionKey,
};
use crate::gateway::NoRequestGateway;
use crate::limits::LimitSet;
use crate::registry::{Declared, Serving};
use crate::runner::{Outcome, RequestEndGuard, RequestProgram, RequestTask, Room, engine_limits};
use crate::shares::Places;

const LIMIT: Duration = Duration::from_secs(10);
const CUTOFF: Duration = Duration::from_secs(11);
const STOP_GRACE: Duration = Duration::from_millis(500);
// Tokio rounds sleeps up to a timer tick.
const TICK: Duration = Duration::from_millis(1);

#[derive(Clone, Copy, PartialEq)]
enum Version {
    Warm,
    Cold,
}

struct Script {
    start: Instant,
    version: Version,
    events: EngineEventSender,
    receiver: Mutex<Option<EngineEventReceiver>>,
    cancelled: Mutex<Option<Duration>>,
}

impl Engine for Script {
    fn load_version<'a>(
        &'a self,
        _: VersionCode,
        deadline: Instant,
    ) -> EngineFuture<'a, Result<(), LoadError>> {
        Box::pin(async move {
            assert_eq!(self.start.elapsed(), Duration::from_secs(2));
            assert_eq!(deadline, self.start + LIMIT);
            advance(Duration::from_secs(6)).await;
            Ok(())
        })
    }

    fn run<'a>(
        &'a self,
        request: EngineRequest,
        _: Arc<dyn Program>,
    ) -> EngineFuture<'a, Result<EngineEventReceiver, SubmitFailure>> {
        Box::pin(async move {
            assert_eq!(request.head.request, "request-1");
            assert_eq!(request.head.limits.deadline, LIMIT - self.start.elapsed());
            if self.version == Version::Cold {
                if self.start.elapsed().is_zero() {
                    advance(Duration::from_secs(2)).await;
                    return Err(SubmitFailure {
                        reason: SubmitError::NotLoaded,
                        request,
                    });
                }
                assert_eq!(self.start.elapsed(), Duration::from_secs(8));
                // Even accepting the retry takes time.
                advance(Duration::from_secs(1)).await;
            }
            Ok(self.receiver.lock().take().expect("accepted only once"))
        })
    }

    fn end(&self, request: String) {
        assert_eq!(request, "request-1");
        assert_eq!(self.cancelled.lock().replace(self.start.elapsed()), None);
    }

    fn stop(&self, _: Duration) -> EngineFuture<'_, bool> {
        Box::pin(std::future::ready(true))
    }
}

#[derive(Clone, Copy)]
enum Race {
    Missing,
    Stop,
    StopAndWatchdog,
    EndAndWatchdog,
    EndAndStopAndWatchdog,
    EndAndStopGrace,
}

async fn exercise(version: Version, race: Race) {
    let (events, receiver) = mpsc::channel(1);
    let engine = Arc::new(Script {
        start: Instant::now(),
        version,
        events,
        receiver: Mutex::new(Some(receiver)),
        cancelled: Mutex::new(None),
    });
    let flight = super::in_flight();
    let app = flight.facts.application();
    let slots = Arc::new(Semaphore::new(1));
    let shares = Places::new(1);
    let key = VersionKey {
        application: vibe_protocol::boundary::EngineApplication {
            name: app.clone(),
            id: None,
        },
        version: Code::Version(1),
    };
    let mut limits = engine_limits(LimitSet::DEFAULTS);
    limits.deadline = LIMIT;
    let task = RequestTask {
        engine: Arc::clone(&engine) as Arc<dyn Engine>,
        deadline: LIMIT,
        serving: Arc::new(Serving {
            application: app.clone(),
            version: 1,
            declared: Arc::new(Declared::default()),
            bundle: Arc::from(""),
            site: None,
        }),
        version: key.clone(),
        request: EngineRequest {
            head: RequestHead {
                request: flight.facts.request.to_string(),
                version: key,
                job: None,
                user_id: flight.facts.user().id.clone(),
                groups: vec![],
                method: RequestMethod::Get,
                url: "/".into(),
                headers: vec![],
                has_body: false,
                content_length: None,
                limits,
            },
            body: RequestBody::None,
        },
        program: Arc::new(RequestProgram::new(
            Arc::clone(&flight),
            Arc::new(NoRequestGateway),
            Arc::default(),
        )),
        permit: Room {
            _share: shares.try_place(app).unwrap(),
            _program: Arc::clone(&slots).try_acquire_owned().unwrap(),
        },
        end_guard: RequestEndGuard {
            in_flight: Arc::clone(&flight),
        },
    };
    let held = || {
        assert_eq!(slots.available_permits(), 0);
        assert!(shares.try_place(app).is_none());
    };
    let end = |event| {
        engine.events.try_send(EngineMessage::Ended(event)).unwrap();
    };
    let mut running = std::pin::pin!(task.run());
    // Poll through submission, including each advance in the cold script.
    for _ in 0..=3 {
        assert!(super::poll_once(&mut running).await);
        held();
        if engine.receiver.lock().is_none() {
            break;
        }
    }
    assert!(engine.receiver.lock().is_none(), "never accepted");
    let first = match race {
        Race::Stop | Race::EndAndStopGrace => Duration::from_secs(1),
        _ => CUTOFF,
    };
    advance(first - engine.start.elapsed() - TICK).await;
    assert!(super::poll_once(&mut running).await);
    held();
    assert_eq!(*engine.cancelled.lock(), None);
    // Cross the timer tick without polling the task. Queue the other
    // contenders before giving the task its next turn.
    advance(2 * TICK).await;
    let mut finish = first;
    let mut cancellation = None;
    match race {
        Race::Missing => cancellation = Some(first + TICK),
        Race::EndAndWatchdog => end(EngineEnd::Limit(EndLimit::Cpu)),
        Race::EndAndStopAndWatchdog => {
            flight.stop.fire_in_tests();
            end(EngineEnd::Limit(EndLimit::Cpu));
        }
        Race::Stop | Race::StopAndWatchdog | Race::EndAndStopGrace => {
            flight.stop.fire_in_tests();
            assert!(super::poll_once(&mut running).await, "stop wins the tie");
            cancellation = Some(first + TICK);
            assert_eq!(*engine.cancelled.lock(), cancellation);
            held();
            finish = engine.start.elapsed() + STOP_GRACE;
            advance(STOP_GRACE - TICK).await;
            assert!(super::poll_once(&mut running).await);
            held();
            advance(2 * TICK).await;
            if matches!(race, Race::EndAndStopGrace) {
                // Only an engine event can confirm the request was given.
                end(EngineEnd::Stopped { given: true });
            }
        }
    }
    let outcome = timeout(Duration::from_secs(20), &mut running)
        .await
        .expect("bounded final wait");
    let elapsed = engine.start.elapsed();
    assert!(
        (finish..=finish + TICK).contains(&elapsed),
        "expected completion at {finish:?}, got {elapsed:?}"
    );
    match race {
        Race::Missing => assert!(
            matches!(outcome, Outcome::Limit(EndLimit::Time)),
            "{outcome:?}"
        ),
        Race::Stop | Race::StopAndWatchdog => {
            assert!(
                matches!(outcome, Outcome::Stopped { given: false }),
                "{outcome:?}"
            );
        }
        Race::EndAndStopGrace => {
            assert!(
                matches!(outcome, Outcome::Stopped { given: true }),
                "{outcome:?}"
            );
        }
        _ => assert!(
            matches!(outcome, Outcome::Limit(EndLimit::Cpu)),
            "{outcome:?}"
        ),
    }
    assert_eq!(*engine.cancelled.lock(), cancellation);
    assert_eq!(slots.available_permits(), 1);
    assert!(shares.try_place(app).is_some());
}

#[tokio::test(start_paused = true)]
async fn warm_missing_end() {
    exercise(Version::Warm, Race::Missing).await;
}

#[tokio::test(start_paused = true)]
async fn loading_and_retry_spend_the_original_budget() {
    exercise(Version::Cold, Race::Missing).await;
}

#[tokio::test(start_paused = true)]
async fn stop_replaces_the_watchdog() {
    exercise(Version::Warm, Race::Stop).await;
}

#[tokio::test(start_paused = true)]
async fn stop_wins_over_a_ready_watchdog() {
    exercise(Version::Warm, Race::StopAndWatchdog).await;
}

#[tokio::test(start_paused = true)]
async fn end_wins_over_a_ready_watchdog() {
    exercise(Version::Warm, Race::EndAndWatchdog).await;
}

#[tokio::test(start_paused = true)]
async fn end_wins_over_both_stop_and_watchdog() {
    exercise(Version::Warm, Race::EndAndStopAndWatchdog).await;
}

#[tokio::test(start_paused = true)]
async fn end_wins_when_stop_grace_expires() {
    exercise(Version::Warm, Race::EndAndStopGrace).await;
}
