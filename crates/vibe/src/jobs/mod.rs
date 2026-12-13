//! Jobs (ADR 0044). The database owns the queue. No work or authority is
//! kept in an in-memory backlog. The API and the gateway share admission.

mod delivery;
pub(crate) use delivery::{Claim, ResultOfRun};

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use crate::boundary::JobEvent;
use crate::calendar::{Interval, Timestamp};
use crate::platform_db::{self, Client, DbError, FromRow, PlatformDatabase, Transaction, column};
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, Found, Registry};
use crate::resource_name::ResourceName;
use crate::tool_credentials::Digest;
use crate::user::{User, UserId};

const WAIT: Duration = Duration::from_secs(5);
const KEEP: Interval = Interval(Duration::from_secs(7 * 24 * 3600));

/// Only a foreground request can provide the authority for enqueue.
pub(crate) enum Origin {
    Local,
    Foreground(Authority),
    Job(JobEvent),
}

#[derive(Clone, Copy)]
pub(crate) enum Authority {
    StandIn,
    Session(i64),
    Tool(Digest),
}

/// Exactly one reference per live row. Only a stand-in keeps Groups here.
struct Binding<'a> {
    digest: Option<&'a [u8]>,
    session: Option<i64>,
    groups: Option<&'a [String]>,
}

impl Authority {
    /// The gate already verified this sign-in (including renewal). Fence
    /// sign-out during a long foreground request or while waiting to start:
    /// take a share lock on that exact live authorization until commit.
    async fn live(self, tx: &Transaction<'_>, user: &UserId) -> Result<bool, DbError> {
        let row = match self {
            Self::StandIn => return Ok(true),
            Self::Tool(digest) => {
                tx.query_opt(
                    "SELECT 1 AS live FROM tool_credentials WHERE digest=$1 AND user_id=$2
                   AND expires_at > clock_timestamp() FOR SHARE",
                    &[&digest.bytes().as_slice(), &user.as_str()],
                )
                .await?
            }
            Self::Session(id) => {
                tx.query_opt(
                    "SELECT 1 AS live FROM sessions WHERE id=$1 AND user_id=$2
                   AND ends_at > clock_timestamp() FOR SHARE",
                    &[&id, &user.as_str()],
                )
                .await?
            }
        };
        Ok(row.is_some())
    }

    fn binding<'a>(&'a self, user: &'a User) -> Binding<'a> {
        let mut binding = Binding {
            digest: None,
            session: None,
            groups: None,
        };
        match self {
            Self::StandIn => binding.groups = Some(&user.groups),
            Self::Session(session) => binding.session = Some(*session),
            Self::Tool(digest) => binding.digest = Some(digest.bytes()),
        }
        binding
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

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Every(i32);

#[derive(Debug, thiserror::Error)]
#[error("give a whole number of seconds between 1 and 31536000")]
pub(crate) struct BadInterval;

impl TryFrom<i32> for Every {
    type Error = BadInterval;

    fn try_from(value: i32) -> Result<Self, BadInterval> {
        (1..=31_536_000)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(BadInterval)
    }
}

impl Every {
    pub(crate) fn parse(text: &str) -> Result<Self, BadInterval> {
        Self::try_from(text.parse::<i32>().map_err(|_| BadInterval)?)
    }

    fn interval(self) -> Interval {
        Interval(Duration::from_secs(u64::from(self.0.unsigned_abs())))
    }

    // A submission can omit the interval but cannot send null. A
    // one-off Job's metadata, on the other hand, always includes null.
    fn specified<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Self::try_from(i32::deserialize(d)?)
            .map(Some)
            .map_err(serde::de::Error::custom)
    }

    fn listed<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Option::<i32>::deserialize(d)?
            .map(Self::try_from)
            .transpose()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submit {
    pub name: ResourceName,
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
    pub id: String,
    pub name: ResourceName,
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
    id: String,
    attempt: i32,
    request: Option<String>,
    state: State,
}

impl FromRow for Job {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let last_run = match column(row, "run_id")? {
            None => None,
            Some(id) => Some(Run {
                id,
                attempt: column(row, "attempt")?,
                request: column(row, "request")?,
                state: column(row, "outcome")?,
            }),
        };
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a Job's User"))?,
            state: column(row, "state")?,
            next_at: column(row, "next_at")?,
            every_seconds: column::<Option<i32>>(row, "every_seconds")?.map(Every),
            last_run,
            reason: column(row, "reason")?,
        })
    }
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

async fn within<T>(
    database: &PlatformDatabase,
    operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
) -> Result<T, DbError> {
    tokio::time::timeout(WAIT, database.pool().run(operation))
        .await
        .map_err(|_| DbError::timed_out("accessing Jobs", WAIT))?
}

/// Short, serialized transitions for installation-wide capacity, claim
/// and retention. Each statement after taking the lock sees the preceding
/// commit. No transaction spans a renewal or Application execution.
async fn writing(client: &mut Client) -> Result<Transaction<'_>, DbError> {
    let tx = client.transaction().await?;
    tx.batch_execute(platform_db::statement_timeout(WAIT).sql())
        .await?;
    tx.query_one("SELECT pg_advisory_xact_lock(20261212, 138) AS locked", &[])
        .await?;
    Ok(tx)
}

async fn read_job(
    tx: &Transaction<'_>,
    app: &ApplicationName,
    user: &UserId,
    id: &str,
) -> Result<Option<Job>, DbError> {
    tx.query_opt(
        "SELECT id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt, request, outcome
         FROM jobs WHERE application=$1 AND user_id=$2 AND id=$3
           AND (ended_at IS NULL OR ended_at > now() - $4::interval) FOR UPDATE",
        &[&app.as_str(), &user.as_str(), &id, &KEEP],
    ).await?.as_ref().map(Job::from_row).transpose()
}

async fn trim(tx: &Transaction<'_>, app: &ApplicationName, user: &UserId) -> Result<(), DbError> {
    tx.execute(
        "DELETE FROM jobs WHERE seq IN (
             SELECT j.seq FROM jobs j WHERE j.application=$1 AND j.user_id=$2 AND j.ended_at IS NOT NULL
             ORDER BY j.ended_at DESC, j.seq DESC OFFSET 100)",
        &[&app.as_str(), &user.as_str()],
    ).await?;
    Ok(())
}

impl Queue<'_> {
    fn admits(&self, app: &ApplicationName, user: &User, job: &ResourceName) -> bool {
        matches!(self.registry.find(app), Found::Known(kept)
            if !kept.disabled()
                && kept.opens(user, &self.registry.membership()) == Reach::In
                && kept.serving().is_some_and(|version| version.declared.jobs.contains(job)))
    }

    pub(crate) async fn list(&self, app: &ApplicationName, user: &UserId) -> Result<List, DbError> {
        within(self.database, async |client: &mut Client| {
            let rows = client.query(
                "SELECT id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt, request, outcome
                 FROM jobs j WHERE application=$1 AND user_id=$2
                 AND (ended_at IS NULL OR ended_at > now() - $3::interval) ORDER BY j.seq DESC LIMIT 200",
                &[&app.as_str(), &user.as_str(), &KEEP],
            ).await?;
            Ok(List { jobs: platform_db::all(&rows)? })
        }).await
    }

    pub(crate) async fn submit(
        &self,
        app: &ApplicationName,
        user: &User,
        authority: Authority,
        input: Submit,
    ) -> Result<Decision, DbError> {
        if input.payload_json.len() > 16 * 1024
            || crate::open::whole_json(input.payload_json.as_bytes()).is_err()
        {
            return Ok(Decision::Invalid);
        }
        let Ok(id) = crate::random::uuid() else {
            return Ok(Decision::Unavailable);
        };
        let id = id.to_string();
        let binding = authority.binding(user);
        let delay = input
            .every_seconds
            .map_or(Interval(Duration::ZERO), Every::interval);
        within(self.database, async |client: &mut Client| {
            let tx = writing(client).await?;
            if !authority.live(&tx, &user.id).await? || !self.admits(app, user, &input.name) {
                return Ok(Decision::NotAllowed);
            }
            let inserted = tx
                .execute(
                    "INSERT INTO jobs (id, application, user_id, name, payload_json, tool_digest,
                                   session_id, stand_in_groups, every_seconds, state, next_at)
                 SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,clock_timestamp() + $11::interval
                 WHERE (SELECT count(*) < 10000
                        AND count(*) FILTER (WHERE application=$2) < 1000
                        AND count(*) FILTER (WHERE application=$2 AND user_id=$3) < 100
                        FROM jobs WHERE ended_at IS NULL)",
                    &[
                        &id,
                        &app.as_str(),
                        &user.id.as_str(),
                        &input.name.as_str(),
                        &input.payload_json,
                        &binding.digest,
                        &binding.session,
                        &binding.groups,
                        &input.every_seconds.map(|e| e.0),
                        &State::Queued,
                        &delay,
                    ],
                )
                .await?;
            if inserted == 0 {
                return Ok(Decision::Full);
            }
            let job = read_job(&tx, app, &user.id, &id)
                .await?
                .ok_or_else(|| DbError::unexpected("the new Job"))?;
            tx.commit().await?;
            Ok(Decision::Accepted(job))
        })
        .await
    }

    pub(crate) async fn change(
        &self,
        app: &ApplicationName,
        user: &User,
        authority: Authority,
        id: &str,
        action: Action,
    ) -> Result<Decision, DbError> {
        within(self.database, async |client: &mut Client| {
            let tx = writing(client).await?;
            let Some(job) = read_job(&tx, app, &user.id, id).await? else { return Ok(Decision::Missing) };
            // Keep a claim even when paused or cancelled. The old worker
            // still occupies a place until it ends or its lease expires.
            match (action, job.state) {
                // Once a one-off has started, a later resume could replay
                // an effect that already succeeded. Cancellation is final.
                (Action::Pause, State::Running) if job.every_seconds.is_none() => {
                    return Ok(Decision::Invalid);
                }
                (Action::Pause, State::Queued | State::Running) => {
                    tx.execute(
                        "UPDATE jobs SET state=$2, next_at=NULL, reason=NULL, check_after=NULL,
                          revision=revision+1 WHERE id=$1",
                        &[&id, &State::Paused],
                    ).await?;
                }
                (Action::Resume, State::Paused | State::Blocked) => {
                    if !authority.live(&tx, &user.id).await? || !self.admits(app, user, &job.name) { return Ok(Decision::NotAllowed); }
                    let binding = authority.binding(user);
                    let delay = job.every_seconds.map_or(Interval(Duration::ZERO), Every::interval);
                    tx.execute(
                        "UPDATE jobs SET state=$2, next_at=clock_timestamp() + $3::interval, reason=NULL, check_after=NULL,
                          revision=revision+1, tool_digest=$4, session_id=$5, stand_in_groups=$6
                         WHERE id=$1",
                        &[&id, &State::Queued, &delay, &binding.digest, &binding.session, &binding.groups],
                    ).await?;
                }
                (Action::Cancel, State::Queued | State::Running | State::Paused | State::Blocked) => {
                    tx.execute(
                        "UPDATE jobs SET state=$2, next_at=NULL, reason=NULL, ended_at=clock_timestamp(),
                          revision=revision+1, tool_digest=NULL, session_id=NULL, stand_in_groups=NULL,
                          payload_json=NULL WHERE id=$1",
                        &[&id, &State::Cancelled],
                    ).await?;
                    trim(&tx, app, &user.id).await?;
                }
                _ => return Ok(Decision::Invalid),
            }
            let changed = read_job(&tx, app, &user.id, id).await?.ok_or_else(|| DbError::unexpected("the changed Job"))?;
            tx.commit().await?;
            Ok(Decision::Accepted(changed))
        }).await
    }
}
