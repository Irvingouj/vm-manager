//! Exact database-clock boundaries and bounded histories of pure decisions.
use super::Workflow;
use crate::calendar::Timestamp;
use crate::job_id::RunId;
use crate::jobs::{Action, Deferral, Every, Reason, ResultOfRun, State};
use crate::request_id::RequestId;

// Signed microsecond offsets from submission, including the instant just
// before the first one-off becomes due.
macro_rules! at {
    ($offset:expr) => {
        Timestamp::from_unix_micros(1_700_000_000_123_456 + $offset)
    };
}

fn new(interval: Option<i32>) -> Workflow {
    let every = interval.map(|n| Every::try_from(n).expect("valid interval"));
    Workflow::new(every, at!(0)).expect("valid schedule")
}

fn uuid(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

fn start(job: &Workflow, now: Timestamp, n: usize) -> Option<Workflow> {
    let run = RunId::try_from(uuid(n)).expect("run id");
    let request = RequestId::try_from(uuid(100 + n)).expect("request id");
    job.dispatch(now, run, request).ok()
}

fn terminal(job: &Workflow, expected: State) {
    assert_eq!(job.state(), expected);
    assert!(job.next_at().is_none());
    assert!(job.running().is_none());
    let now = at!(1_000_000_000);
    assert!(start(job, now, 10).is_none());
    for action in [Action::Pause, Action::Resume, Action::Cancel] {
        assert!(job.manage(action, now).is_err());
    }
    for outcome in [
        ResultOfRun::Succeeded,
        ResultOfRun::Failed,
        ResultOfRun::Blocked(Reason::Access),
        ResultOfRun::Later(Deferral::Authorization),
    ] {
        assert!(job.finish(outcome, now).is_err());
    }
}

#[test]
fn retry_boundaries_are_measured_from_failure_with_a_single_occurrence() {
    for (interval, initial) in [(None, 0), (Some(7), 7_000_000)] {
        let mut job = new(interval);
        // (dispatch deadline, observed failure, next deadline), in microseconds.
        for (index, (due, failed, next)) in [
            (initial, initial + 23, Some(initial + 1_000_023)),
            (
                initial + 1_000_023,
                initial + 1_000_071,
                Some(initial + 6_000_071),
            ),
            (initial + 6_000_071, initial + 6_000_099, None),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(job.state(), State::Queued);
            assert!(job.next_at() == Some(at!(due)));
            assert!(start(&job, at!(due - 1), index).is_none());
            let running = start(&job, at!(due), index).expect("dispatch at deadline");
            assert_eq!(running.state(), State::Running);
            assert!(running.next_at().is_none());
            let attempt = running.running().expect("dispatched attempt");
            assert_eq!(attempt.run_id().as_str(), uuid(0));
            assert_eq!(attempt.request_id().as_str(), uuid(index + 100));
            assert_eq!(
                attempt.number().number(),
                i32::try_from(index + 1).expect("attempt")
            );
            assert!(attempt.scheduled() == at!(initial));
            assert!(start(&running, at!(failed), 9).is_none());
            job = running
                .finish(ResultOfRun::Failed, at!(failed))
                .expect("settled");
            assert!(job.next_at() == next.map(|due| at!(due)));
        }
        terminal(&job, State::Failed);
    }
}

#[test]
fn coalescing_and_resume_anchor_a_new_tick_to_the_observed_clock() {
    let queued = new(Some(3));
    assert!(queued.next_at() == Some(at!(3_000_000)));
    let late = start(&queued, at!(38_000_000), 1).expect("late tick");
    assert!(late.running().expect("attempt").scheduled() == at!(3_000_000));
    let next = late
        .finish(ResultOfRun::Succeeded, at!(40_000_007))
        .expect("next tick");
    assert!(next.next_at() == Some(at!(43_000_007)));
    let paused = next.manage(Action::Pause, at!(42_000_000)).expect("pause");
    assert_eq!(paused.state(), State::Paused);
    assert!(paused.next_at().is_none());
    assert!(start(&paused, at!(50_000_000), 2).is_none());
    let resumed = paused
        .manage(Action::Resume, at!(56_000_000))
        .expect("resume");
    assert!(resumed.next_at() == Some(at!(59_000_000)));
    let second = start(&resumed, at!(59_000_000), 3).expect("new occurrence");
    let attempt = second.running().expect("running");
    assert_eq!(attempt.run_id().as_str(), uuid(3));
    assert_eq!(attempt.number().number(), 1);
    assert!(attempt.scheduled() == at!(59_000_000));
}

#[test]
fn a_deferral_never_changes_the_deadline_or_spends_a_retry() {
    let first = start(&new(None), at!(0), 1).expect("one-off");
    let retry = first.finish(ResultOfRun::Failed, at!(7)).expect("retry");
    let paused = retry.manage(Action::Pause, at!(8)).expect("pause");
    let queued = paused.manage(Action::Resume, at!(9)).expect("resume");
    assert!(start(&queued, at!(1_000_006), 2).is_none());
    let deferred = queued
        .finish(ResultOfRun::Later(Deferral::Authorization), at!(1_000_007))
        .expect("deferred check");
    assert_eq!(deferred.state(), State::Queued);
    assert!(deferred.next_at() == Some(at!(1_000_007)));
    assert!(start(&deferred, at!(6_000_006), 3).is_none());
    let second = start(&deferred, at!(6_000_007), 4).expect("authorized");
    let attempt = second.running().expect("retry");
    assert_eq!(attempt.run_id().as_str(), uuid(1));
    assert_eq!(attempt.number().number(), 2);
    assert!(attempt.scheduled() == at!(0));
    terminal(
        &second
            .finish(ResultOfRun::Succeeded, at!(6_000_009))
            .expect("success"),
        State::Succeeded,
    );
}

#[test]
fn a_block_after_dispatch_spends_an_attempt_but_a_block_before_it_does_not() {
    let mut job = new(None);
    for n in 1..=3 {
        let blocked = job
            .finish(ResultOfRun::Blocked(Reason::Access), at!(10 * n))
            .expect("blocked before start");
        assert_eq!(blocked.state(), State::Blocked);
        assert!(start(&blocked, at!(10 * n + 1), 9).is_none());
        let resumed = blocked
            .manage(Action::Resume, at!(10 * n + 2))
            .expect("owner resumes");
        let running =
            start(&resumed, at!(10 * n + 2), usize::try_from(n).expect("id")).expect("start");
        let attempt = running.running().expect("attempt");
        assert_eq!(attempt.run_id().as_str(), uuid(1));
        assert_eq!(i64::from(attempt.number().number()), n);
        assert!(running.manage(Action::Pause, at!(10 * n + 3)).is_err());
        terminal(
            &running
                .manage(Action::Cancel, at!(10 * n + 3))
                .expect("cancel"),
            State::Cancelled,
        );
        job = running
            .finish(ResultOfRun::Blocked(Reason::Access), at!(10 * n + 4))
            .expect("interrupted");
        if n < 3 {
            assert_eq!(job.state(), State::Blocked);
            job = job.manage(Action::Resume, at!(10 * n + 5)).expect("resume");
        }
    }
    terminal(&job, State::Failed);
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Dispatch,
    Succeed,
    Fail,
    Defer,
    Block,
    Pause,
    Resume,
    Cancel,
}

#[test]
fn every_accepted_prefix_preserves_the_occurrence_budget_identity_and_time() {
    for interval in [None, Some(2)] {
        explore(&new(interval), interval, &mut Vec::new(), &mut Vec::new());
    }
}

// Exhaust all accepted paths of at most eight events. Five seconds per
// step makes every retry and deferral reachable. IDs are unique by depth.
// The history contains actual dispatches, independent of internal state.
fn explore(
    job: &Workflow,
    interval: Option<i32>,
    trace: &mut Vec<Event>,
    history: &mut Vec<(String, Timestamp)>,
) {
    use Event::{Block, Cancel, Defer, Dispatch, Fail, Pause, Resume, Succeed};

    if trace.len() == 8 {
        return;
    }
    let depth = trace.len() + 1;
    let now = at!(i64::try_from(depth).expect("bounded depth") * 5_000_000);
    for event in [Dispatch, Succeed, Fail, Defer, Block, Pause, Resume, Cancel] {
        trace.push(event);
        let next = match event {
            Dispatch => start(job, now, depth),
            Succeed => job.finish(ResultOfRun::Succeeded, now).ok(),
            Fail => job.finish(ResultOfRun::Failed, now).ok(),
            Defer => job
                .finish(ResultOfRun::Later(Deferral::Authorization), now)
                .ok(),
            Block => job.finish(ResultOfRun::Blocked(Reason::Access), now).ok(),
            Pause => job.manage(Action::Pause, now).ok(),
            Resume => job.manage(Action::Resume, now).ok(),
            Cancel => job.manage(Action::Cancel, now).ok(),
        };
        if let Some(next) = next {
            assert!(
                !matches!(
                    job.state(),
                    State::Succeeded | State::Failed | State::Cancelled
                ),
                "interval={interval:?} {trace:?}"
            );
            if matches!(event, Dispatch) {
                assert_eq!(
                    job.state(),
                    State::Queued,
                    "interval={interval:?} {trace:?}"
                );
                assert!(
                    job.next_at().is_some_and(|due| due <= now),
                    "interval={interval:?} {trace:?}"
                );
                assert_eq!(
                    next.state(),
                    State::Running,
                    "interval={interval:?} {trace:?}"
                );
                assert!(next.running().is_some(), "interval={interval:?} {trace:?}");
                let attempt = next.running().expect("dispatched");
                assert_eq!(
                    attempt.request_id().as_str(),
                    uuid(100 + depth),
                    "interval={interval:?} {trace:?}"
                );
                let run = attempt.run_id().as_str();
                let mut count = 1;
                for (previous, scheduled) in history.iter() {
                    assert!(
                        interval.is_some() || previous == run,
                        "interval={interval:?} {trace:?}"
                    );
                    if previous == run {
                        count += 1;
                        assert!(
                            attempt.scheduled() == *scheduled,
                            "interval={interval:?} {trace:?}"
                        );
                    }
                }
                assert!(count <= 3, "interval={interval:?} {trace:?}");
                assert_eq!(
                    attempt.number().number(),
                    count,
                    "interval={interval:?} {trace:?}"
                );
                if count == 1 {
                    assert_eq!(run, uuid(depth), "interval={interval:?} {trace:?}");
                    assert!(
                        Some(attempt.scheduled()) == job.next_at(),
                        "interval={interval:?} {trace:?}"
                    );
                }
                history.push((run.to_owned(), attempt.scheduled()));
            }
            explore(&next, interval, trace, history);
            if matches!(event, Dispatch) {
                history.pop();
            }
        }
        trace.pop();
    }
}
