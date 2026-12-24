//! A Job id names work in the queue. A run id travels to Application code
//! and stays with one occurrence through its retries.
//!
//! ```
//! use vibe::boundary::JobEvent;
//! use vibe::job_id::{JobId, RunId};
//!
//! fn name_run(event: &mut JobEvent, run: RunId) {
//!     event.id = run;
//! }
//! let spelling = "e927e3f8-0656-4e2d-9fb2-eb0021309404";
//! let job = JobId::try_from(spelling.to_owned()).unwrap();
//! let run = RunId::try_from(spelling.to_owned()).unwrap();
//! assert_eq!(job.as_str(), spelling);
//! assert_eq!(run.as_str(), spelling);
//! assert!(JobId::try_from("invalid".to_owned()).is_err());
//! assert!(RunId::try_from("invalid".to_owned()).is_err());
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::job_id::{JobId, RunId};
//! fn queue_handle(run: RunId) -> JobId {
//!     run
//! }
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::job_id::{JobId, RunId};
//! fn occurrence(job: JobId) -> RunId {
//!     job
//! }
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::boundary::JobEvent;
//! use vibe::job_id::JobId;
//! fn name_run(event: &mut JobEvent, job: JobId) {
//!     event.id = job;
//! }
//! ```

use serde::{Deserialize, Serialize};
use vibe_protocol::identifier::{InvalidId, check_id};

use crate::random::{self, NoRandomness};

pub(crate) use vibe_protocol::job::AttemptNumber;
pub use vibe_protocol::job::RunId;

// Shared by the Job queue and the Application deletion transaction.
words! {
    State {
        Queued => "queued",
        Running => "running",
        Paused => "paused",
        Blocked => "blocked",
        Succeeded => "succeeded",
        Failed => "failed",
        Cancelled => "cancelled",
    }
}
sql_words!(State, "an unknown Job state");

#[derive(Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct JobId(String);

impl TryFrom<String> for JobId {
    type Error = InvalidId;

    fn try_from(text: String) -> Result<Self, InvalidId> {
        check_id(&text)?;
        Ok(Self(text))
    }
}

impl JobId {
    pub(crate) fn fresh() -> Result<Self, NoRandomness> {
        Ok(Self(random::uuid()?.to_string()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) struct LeaseId(String);

impl TryFrom<String> for LeaseId {
    type Error = InvalidId;

    fn try_from(text: String) -> Result<Self, InvalidId> {
        check_id(&text)?;
        Ok(Self(text))
    }
}

impl LeaseId {
    pub(crate) fn fresh() -> Result<Self, NoRandomness> {
        Ok(Self(random::uuid()?.to_string()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Revision(i64);

impl Revision {
    pub(crate) fn new(value: i64) -> Option<Self> {
        (value >= 0).then_some(Self(value))
    }

    pub(crate) fn next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }

    pub(crate) fn stored(self) -> i64 {
        self.0
    }
}
