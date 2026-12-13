//! Jobs (ADR 0044). The database owns the queue. No work or authority is
//! kept in an in-memory backlog. The API and the gateway share admission.

mod model;
mod schedule;
mod store;
pub(crate) use model::{Deferral, ResultOfRun};
pub(crate) use schedule::Every;
pub(crate) use store::{CheckedDispatch, Claim, Dispatch, Start};

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::boundary::JobEvent;
use crate::calendar::Timestamp;
use crate::job_id::{AttemptNumber, JobId, RunId};
use crate::platform_db::PlatformDatabase;
use crate::registry::{ApplicationName, Registry};
use crate::request_id::RequestId;
use crate::resource_name::JobName;
use crate::tool_credentials::Digest;
use crate::user::UserId;

/// The API can manage work for a tool sign-in or the installation's
/// own stand-in. A browser session never grants management authority.
pub(crate) struct Management<'a> {
    pub application: &'a ApplicationName,
    pub caller: &'a crate::api_login::Manager,
}

#[derive(Clone, Copy)]
pub(crate) enum Authority {
    StandIn,
    Session(i64),
    Tool(Digest),
}

/// A claim keeps the bounded input while the runner owns the attempt.
struct Input {
    name: JobName,
    payload_json: String,
}

pub(crate) struct Event {
    input: Arc<Input>,
    attempt: model::Attempt,
}

impl Event {
    pub(crate) fn wire(&self) -> JobEvent {
        // The engine request owns its bounded copy independently of the
        // reservation, which stays with the worker through settlement.
        JobEvent {
            id: self.attempt.run_id().clone(),
            name: self.input.name.clone(),
            attempt: self.attempt.number(),
            scheduled: self.attempt.scheduled().text(),
            payload_json: self.input.payload_json.clone(),
        }
    }
}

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

words! {
    Reason {
        Authority => "sign-in-ended",
        AuthorizationUnavailable => "authorization-unavailable",
        Access => "application-unavailable",
        Failure => "execution-failed",
    }
}
sql_words!(Reason, "an unknown Job reason");

words! {
    Action {
        Pause => "pause",
        Resume => "resume",
        Cancel => "cancel",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OneOff {
    name: JobName,
    payload_json: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submit {
    pub name: JobName,
    #[serde(default = "null_payload")]
    pub payload_json: String,
    #[serde(
        default,
        deserialize_with = "Every::specified",
        skip_serializing_if = "Option::is_none"
    )]
    pub every_seconds: Option<Every>,
}

fn null_payload() -> String {
    "null".to_owned()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    #[serde(deserialize_with = "action_word")]
    pub action: Action,
}

// A unit variant's object encoding is not an action word.
fn action_word<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Action, D::Error> {
    Action::of(&String::deserialize(d)?)
        .ok_or_else(|| serde::de::Error::custom("unknown Job action"))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct List {
    pub jobs: Vec<Job>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Job {
    pub id: JobId,
    pub name: JobName,
    pub user: UserId,
    pub state: State,
    #[serde(deserialize_with = "Every::listed")]
    pub every_seconds: Option<Every>,
    pub next_at: Option<Timestamp>,
    pub last_run: Option<Run>,
    pub reason: Option<Reason>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Run {
    id: RunId,
    attempt: AttemptNumber,
    request: RequestId,
    state: State,
}

pub(crate) enum Decision {
    Accepted(Job),
    Missing,
    NotAllowed,
    Invalid,
    Full,
    Unavailable,
}

pub(crate) struct Queue<'a> {
    pub database: &'a PlatformDatabase,
    pub registry: &'a Registry,
}
