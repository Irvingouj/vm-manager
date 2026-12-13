//! Pure decisions for one Job. Reservation and management revision are
//! independent of this lifecycle. An old worker may still hold a place
//! while the Job is paused, cancelled, or waiting for a new tick.

use std::sync::Arc;
use std::time::Duration;

use super::{Action, Every, Reason, Run, State};
use crate::calendar::Timestamp;
use crate::job_id::{AttemptNumber, RunId};
use crate::request_id::RequestId;

#[derive(Clone, Copy)]
pub(crate) enum ResultOfRun {
    Obsolete,
    Succeeded,
    Failed,
    Blocked(Reason),
    Later(Deferral),
}

impl ResultOfRun {
    /// A worker superseded by management can report only its own outcome.
    pub(super) fn outcome(self) -> Option<State> {
        match self {
            Self::Succeeded => Some(State::Succeeded),
            Self::Failed => Some(State::Failed),
            Self::Blocked(_) => Some(State::Blocked),
            Self::Obsolete | Self::Later(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Deferral {
    Authorization,
    Dispatch,
}

impl Deferral {
    fn reason(self) -> Option<Reason> {
        match self {
            Self::Authorization => Some(Reason::AuthorizationUnavailable),
            Self::Dispatch => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Rejection {
    #[error("invalid Job transition")]
    Invalid,
    #[error("inconsistent Job history")]
    Damaged,
    #[error("Job deadline out of range")]
    Deadline,
}

use Rejection::{Damaged, Deadline, Invalid};

struct Occurrence {
    id: RunId,
    scheduled: Timestamp,
}

pub(super) struct Attempt {
    occurrence: Arc<Occurrence>,
    number: AttemptNumber,
    request: RequestId,
}

impl Attempt {
    pub(super) fn run_id(&self) -> &RunId {
        &self.occurrence.id
    }

    pub(super) fn scheduled(&self) -> Timestamp {
        self.occurrence.scheduled
    }

    pub(super) fn number(&self) -> AttemptNumber {
        self.number
    }

    pub(super) fn request_id(&self) -> &RequestId {
        &self.request
    }

    fn retry(&self) -> Option<Pending> {
        Some(Pending::Retry(Retry {
            occurrence: Arc::clone(&self.occurrence),
            number: self.number.next()?,
        }))
    }
}

#[derive(Clone)]
struct Retry {
    occurrence: Arc<Occurrence>,
    number: AttemptNumber,
}

#[derive(Clone, Copy)]
enum Fresh {
    First,
    Tick,
}

#[derive(Clone)]
enum Pending {
    Fresh(Fresh),
    Retry(Retry),
}

enum Paused {
    Fresh(Fresh),
    Retry {
        work: Retry,
        earliest: Option<Timestamp>,
    },
}

impl Pending {
    fn pause(self, earliest: Option<Timestamp>) -> Phase {
        Phase::Paused(match self {
            Self::Fresh(work) => Paused::Fresh(work),
            Self::Retry(work) => Paused::Retry { work, earliest },
        })
    }
}

struct Recheck {
    at: Timestamp,
    cause: Deferral,
}

struct Waiting {
    work: Pending,
    due: Timestamp,
    recheck: Option<Recheck>,
}

impl Waiting {
    fn ready(&self, now: Timestamp) -> bool {
        self.due <= now && self.recheck.as_ref().is_none_or(|check| check.at <= now)
    }
}

enum End {
    Succeeded,
    Failed,
    Cancelled,
}

enum Phase {
    Queued(Waiting),
    Running(Attempt),
    Paused(Paused),
    Blocked {
        reason: Reason,
        // A v0.1.8 one-off blocked on its final attempt has no continuation.
        resume: Option<Pending>,
    },
    Ended {
        end: End,
        at: Timestamp,
    },
}

pub(super) struct Workflow {
    every: Option<Every>,
    phase: Phase,
}

#[derive(PartialEq, Eq)]
pub(super) enum Occupancy {
    Free,
    Held,
}

/// The nullable shape of database step 27 is confined to restoration.
/// A prior run is history. It identifies future work only for a retry.
pub(super) struct Stored {
    pub state: State,
    pub every: Option<Every>,
    pub next_at: Option<Timestamp>,
    pub check_after: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub reason: Option<Reason>,
    pub occupancy: Occupancy,
    pub retry: bool,
    pub last: Option<Run>,
    pub scheduled_at: Option<Timestamp>,
}

impl Workflow {
    pub(super) fn new(every: Option<Every>, now: Timestamp) -> Result<Self, Rejection> {
        let due = next_tick(every, now)?;
        Ok(Self {
            every,
            phase: queued(Pending::Fresh(Fresh::First), due),
        })
    }

    pub(super) fn restore(saved: Stored) -> Result<Self, Rejection> {
        let every = saved.every;
        let history = match (saved.last, saved.scheduled_at) {
            (None, None) => None,
            (Some(run), Some(scheduled)) => Some((
                run.state,
                Attempt {
                    occurrence: Arc::new(Occurrence {
                        id: run.id,
                        scheduled,
                    }),
                    request: run.request,
                    number: run.attempt,
                },
            )),
            _ => return Err(Damaged),
        };
        // v0.1.8 could clear retry on an interrupted or resumed one-off.
        // It can never have a second occurrence.
        let continuation = || match &history {
            None if !saved.retry => Ok(Some(Pending::Fresh(Fresh::First))),
            Some((outcome, attempt)) if saved.retry || every.is_none() => {
                if !matches!(outcome, State::Blocked | State::Failed) {
                    return Err(Damaged);
                }
                Ok(attempt.retry())
            }
            // A paused recurring Job can be resumed while its old worker
            // still owns a place. Its outstanding outcome is history only.
            Some((State::Running, _)) if saved.occupancy == Occupancy::Free => Err(Damaged),
            Some((State::Running | State::Succeeded | State::Blocked | State::Failed, _)) => {
                Ok(Some(Pending::Fresh(Fresh::Tick)))
            }
            Some(_) => Err(Damaged),
            None => Err(Damaged),
        };
        if saved.state != State::Queued && saved.next_at.is_some() {
            return Err(Damaged);
        }
        let phase = match (saved.state, saved.ended_at) {
            (State::Queued, None) => Phase::Queued(Waiting {
                work: continuation()?.ok_or(Damaged)?,
                due: saved.next_at.ok_or(Damaged)?,
                recheck: match (saved.check_after, saved.reason) {
                    (Some(at), Some(Reason::AuthorizationUnavailable)) => Some(Recheck {
                        at,
                        cause: Deferral::Authorization,
                    }),
                    (Some(at), None) => Some(Recheck {
                        at,
                        cause: Deferral::Dispatch,
                    }),
                    (None, None | Some(Reason::AuthorizationUnavailable)) => None,
                    _ => return Err(Damaged),
                },
            }),
            (State::Running, None)
                if !saved.retry
                    && saved.reason.is_none()
                    && saved.check_after.is_none()
                    && saved.occupancy == Occupancy::Held =>
            {
                let Some((State::Running, attempt)) = history else {
                    return Err(Damaged);
                };
                Phase::Running(attempt)
            }
            (State::Paused, None) if saved.reason.is_none() => {
                continuation()?.ok_or(Damaged)?.pause(saved.check_after)
            }
            (State::Blocked, None) => {
                let Some(reason @ (Reason::Access | Reason::Authority)) = saved.reason else {
                    return Err(Damaged);
                };
                // A damaged or exhausted history permits cancellation only.
                Phase::Blocked {
                    reason,
                    resume: continuation().ok().flatten(),
                }
            }
            (State::Succeeded, Some(at)) => Phase::Ended {
                end: End::Succeeded,
                at,
            },
            (State::Failed, Some(at)) => Phase::Ended {
                end: End::Failed,
                at,
            },
            (State::Cancelled, Some(at)) => Phase::Ended {
                end: End::Cancelled,
                at,
            },
            _ => return Err(Damaged),
        };
        Ok(Self { every, phase })
    }

    pub(super) fn manage(&self, action: Action, now: Timestamp) -> Result<Self, Rejection> {
        let phase = match (action, &self.phase) {
            (_, Phase::Ended { .. }) => return Err(Invalid),
            (Action::Cancel, _) => Phase::Ended {
                end: End::Cancelled,
                at: now,
            },
            (Action::Pause, Phase::Queued(waiting)) => {
                waiting.work.clone().pause(Some(waiting.due))
            }
            (Action::Pause, Phase::Running(_)) if self.every.is_some() => {
                Phase::Paused(Paused::Fresh(Fresh::Tick))
            }
            (Action::Resume, Phase::Paused(Paused::Fresh(work))) => {
                queued(Pending::Fresh(*work), next_tick(self.every, now)?)
            }
            // Old paused retries have no surviving deadline.
            (Action::Resume, Phase::Paused(Paused::Retry { work, earliest })) => {
                queued(Pending::Retry(work.clone()), earliest.unwrap_or(now))
            }
            (
                Action::Resume,
                Phase::Blocked {
                    resume: Some(work), ..
                },
            ) => queued(work.clone(), next_tick(self.every, now)?),
            _ => return Err(Invalid),
        };
        Ok(Self {
            every: self.every,
            phase,
        })
    }

    fn due(&self, now: Timestamp) -> Result<&Waiting, Rejection> {
        match &self.phase {
            Phase::Queued(waiting) if waiting.ready(now) => Ok(waiting),
            _ => Err(Invalid),
        }
    }

    pub(super) fn dispatch(
        &self,
        now: Timestamp,
        fresh: RunId,
        request: RequestId,
    ) -> Result<Self, Rejection> {
        let waiting = self.due(now)?;
        let (occurrence, number) = match &waiting.work {
            Pending::Fresh(_) => (
                Arc::new(Occurrence {
                    id: fresh,
                    scheduled: waiting.due,
                }),
                AttemptNumber::FIRST,
            ),
            Pending::Retry(retry) => (Arc::clone(&retry.occurrence), retry.number),
        };
        Ok(Self {
            every: self.every,
            phase: Phase::Running(Attempt {
                occurrence,
                number,
                request,
            }),
        })
    }

    pub(super) fn finish(&self, result: ResultOfRun, now: Timestamp) -> Result<Self, Rejection> {
        let failed = Phase::Ended {
            end: End::Failed,
            at: now,
        };
        let phase = match (&self.phase, result) {
            (Phase::Queued(_), ResultOfRun::Later(cause)) => {
                let waiting = self.due(now)?;
                Phase::Queued(Waiting {
                    work: waiting.work.clone(),
                    due: waiting.due,
                    recheck: Some(Recheck {
                        at: now.plus(Duration::from_secs(5)).ok_or(Deadline)?,
                        cause,
                    }),
                })
            }
            (Phase::Queued(_), ResultOfRun::Blocked(reason)) => Phase::Blocked {
                reason,
                resume: Some(self.due(now)?.work.clone()),
            },
            (Phase::Running(_), ResultOfRun::Succeeded) => match self.every {
                Some(_) => queued(Pending::Fresh(Fresh::Tick), next_tick(self.every, now)?),
                None => Phase::Ended {
                    end: End::Succeeded,
                    at: now,
                },
            },
            (Phase::Running(attempt), ResultOfRun::Failed) => match attempt.retry() {
                Some(work) => {
                    let seconds = if attempt.number == AttemptNumber::FIRST {
                        1
                    } else {
                        5
                    };
                    queued(
                        work,
                        now.plus(Duration::from_secs(seconds)).ok_or(Deadline)?,
                    )
                }
                None => failed,
            },
            (Phase::Running(attempt), ResultOfRun::Blocked(reason)) => {
                let resume = if self.every.is_some() {
                    Some(Pending::Fresh(Fresh::Tick))
                } else {
                    attempt.retry()
                };
                match resume {
                    Some(_) => Phase::Blocked { reason, resume },
                    None => failed,
                }
            }
            _ => return Err(Invalid),
        };
        Ok(Self {
            every: self.every,
            phase,
        })
    }

    pub(super) fn state(&self) -> State {
        match self.phase {
            Phase::Queued(_) => State::Queued,
            Phase::Running(_) => State::Running,
            Phase::Paused(_) => State::Paused,
            Phase::Blocked { .. } => State::Blocked,
            Phase::Ended {
                end: End::Succeeded,
                ..
            } => State::Succeeded,
            Phase::Ended {
                end: End::Failed, ..
            } => State::Failed,
            Phase::Ended {
                end: End::Cancelled,
                ..
            } => State::Cancelled,
        }
    }

    pub(super) fn next_at(&self) -> Option<Timestamp> {
        match &self.phase {
            Phase::Queued(waiting) => Some(waiting.due),
            _ => None,
        }
    }

    pub(super) fn into_attempt(self) -> Option<Attempt> {
        match self.phase {
            Phase::Running(attempt) => Some(attempt),
            _ => None,
        }
    }

    pub(super) fn running(&self) -> Option<&Attempt> {
        match &self.phase {
            Phase::Running(attempt) => Some(attempt),
            _ => None,
        }
    }

    pub(super) fn check_after(&self) -> Option<Timestamp> {
        match &self.phase {
            Phase::Queued(waiting) => waiting.recheck.as_ref().map(|check| check.at),
            Phase::Paused(Paused::Retry { earliest, .. }) => *earliest,
            _ => None,
        }
    }

    pub(super) fn reason(&self) -> Option<Reason> {
        match &self.phase {
            Phase::Queued(waiting) => waiting.recheck.as_ref()?.cause.reason(),
            Phase::Blocked { reason, .. } => Some(*reason),
            Phase::Ended {
                end: End::Failed, ..
            } => Some(Reason::Failure),
            _ => None,
        }
    }

    /// An interruption on the final one-off attempt exhausts it.
    pub(super) fn settled_outcome(&self, result: ResultOfRun) -> Option<State> {
        if self.state() == State::Failed {
            Some(State::Failed)
        } else {
            result.outcome()
        }
    }

    pub(super) fn ended_at(&self) -> Option<Timestamp> {
        match &self.phase {
            Phase::Ended { at, .. } => Some(*at),
            _ => None,
        }
    }

    pub(super) fn retry(&self) -> bool {
        let work = match &self.phase {
            Phase::Queued(waiting) => Some(&waiting.work),
            Phase::Paused(Paused::Retry { .. }) => return true,
            Phase::Blocked { resume, .. } => resume.as_ref(),
            _ => None,
        };
        matches!(work, Some(Pending::Retry(_)))
    }
}

fn next_tick(every: Option<Every>, now: Timestamp) -> Result<Timestamp, Rejection> {
    now.plus(every.map_or(Duration::ZERO, Every::duration))
        .ok_or(Deadline)
}

fn queued(work: Pending, due: Timestamp) -> Phase {
    Phase::Queued(Waiting {
        work,
        due,
        recheck: None,
    })
}

#[cfg(test)]
mod tests;
