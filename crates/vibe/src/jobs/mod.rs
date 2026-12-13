//! Jobs (ADR 0044). The database owns the queue. No work or authority is
//! kept in an in-memory backlog. The API and the gateway share admission.

mod delivery;
mod schedule;
pub(crate) use delivery::{Claim, Deferral, ResultOfRun, Start};
pub(crate) use schedule::Every;

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use crate::boundary::JobEvent;
use crate::calendar::{Interval, Timestamp};
use crate::job_id::{AttemptNumber, JobId, LeaseId, Revision, RunId};
use crate::platform_db::{self, Client, DbError, FromRow, PlatformDatabase, Transaction, column};
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, Found, Registry};
use crate::request_id::RequestId;
use crate::resource_name::JobName;
use crate::tool_credentials::Digest;
use crate::user::{User, UserId};

const WAIT: Duration = Duration::from_secs(5);
const KEEP: Interval = Interval(Duration::from_secs(7 * 24 * 3600));

/// Only a foreground request can provide the authority for enqueue.
pub(crate) enum Origin {
    Local,
    Foreground(Authority),
    Job(Arc<delivery::Event>),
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

/// A run first exists when begin writes all four columns together.
/// The queue can settle damage under a lock. Metadata reads must refuse it.
enum History {
    Empty,
    Last(Run),
    Damaged,
}

impl FromRow for History {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let id = column::<Option<String>>(row, "run_id")?.map(RunId::try_from);
        let attempt = column::<Option<i32>>(row, "attempt")?.map(AttemptNumber::try_from);
        let request = column::<Option<String>>(row, "request")?.map(RequestId::try_from);
        Ok(match (id, attempt, request, column(row, "outcome")?) {
            (None, None, None, None) => Self::Empty,
            (Some(Ok(id)), Some(Ok(attempt)), Some(Ok(request)), Some(state)) => Self::Last(Run {
                id,
                attempt,
                request,
                state,
            }),
            _ => Self::Damaged,
        })
    }
}

struct Managed {
    job: Job,
    revision: Revision,
}

impl FromRow for Managed {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let last_run = match History::from_row(row)? {
            History::Empty => None,
            History::Last(run) => Some(run),
            History::Damaged => return Err(DbError::unexpected("a Job's last run")),
        };
        column::<Option<String>>(row, "lease")?
            .map(LeaseId::try_from)
            .transpose()
            .map_err(|_| DbError::unexpected("a Job's lease"))?;
        let revision = Revision::new(column(row, "revision")?)
            .ok_or_else(|| DbError::unexpected("a Job's revision"))?;
        let job = Job {
            id: JobId::try_from(column::<String>(row, "id")?)
                .map_err(|_| DbError::unexpected("a Job's id"))?,
            name: column(row, "name")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a Job's User"))?,
            state: column(row, "state")?,
            next_at: column(row, "next_at")?,
            every_seconds: Every::optional(column(row, "every_seconds")?)
                .map_err(|_| DbError::unexpected("a Job's interval"))?,
            last_run,
            reason: column(row, "reason")?,
        };
        Ok(Self { job, revision })
    }
}

impl FromRow for Job {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Managed::from_row(row).map(|stored| stored.job)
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
    id: &JobId,
) -> Result<Option<Managed>, DbError> {
    tx.query_opt(
        "SELECT id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt, request, outcome, lease, revision
         FROM jobs WHERE application=$1 AND user_id=$2 AND id=$3
           AND (ended_at IS NULL OR ended_at > now() - $4::interval) FOR UPDATE",
        &[&app.as_str(), &user.as_str(), &id.as_str(), &KEEP],
    ).await?.as_ref().map(Managed::from_row).transpose()
}

async fn trim(tx: &Transaction<'_>, app: &ApplicationName, user: &UserId) -> Result<(), DbError> {
    // A cancellation may still own one of the four worker places.
    // Count it inside the history bound and trim unoccupied results first.
    tx.execute(
        "DELETE FROM jobs WHERE lease IS NULL AND seq IN (
             SELECT j.seq FROM jobs j WHERE j.application=$1 AND j.user_id=$2 AND j.ended_at IS NOT NULL
             ORDER BY (j.lease IS NOT NULL) DESC, j.ended_at DESC, j.seq DESC OFFSET 100)",
        &[&app.as_str(), &user.as_str()],
    ).await?;
    Ok(())
}

impl Queue<'_> {
    fn admits(&self, app: &ApplicationName, user: &User, job: &JobName) -> bool {
        matches!(self.registry.find(app), Found::Known(kept)
            if !kept.disabled()
                && kept.opens(user, &self.registry.membership()) == Reach::In
                && kept.serving().is_some_and(|version| version.declared.jobs.contains(job)))
    }

    pub(crate) async fn list(&self, app: &ApplicationName, user: &UserId) -> Result<List, DbError> {
        within(self.database, async |client: &mut Client| {
            let rows = client.query(
                "SELECT id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt, request, outcome, lease, revision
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
        let Ok(id) = JobId::fresh() else {
            return Ok(Decision::Unavailable);
        };
        let binding = authority.binding(user);
        let stored = input
            .every_seconds
            .map(Every::stored)
            .transpose()
            .map_err(|_| DbError::unexpected("a Job's interval"))?;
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
                        &id.as_str(),
                        &app.as_str(),
                        &user.id.as_str(),
                        &input.name.as_str(),
                        &input.payload_json,
                        &binding.digest,
                        &binding.session,
                        &binding.groups,
                        &stored,
                        &State::Queued,
                        &delay,
                    ],
                )
                .await?;
            if inserted == 0 {
                return Ok(Decision::Full);
            }
            let stored_job = read_job(&tx, app, &user.id, &id)
                .await?
                .ok_or_else(|| DbError::unexpected("the new Job"))?;
            tx.commit().await?;
            Ok(Decision::Accepted(stored_job.job))
        })
        .await
    }

    pub(crate) async fn change(
        &self,
        app: &ApplicationName,
        user: &User,
        authority: Authority,
        id: &JobId,
        action: Action,
    ) -> Result<Decision, DbError> {
        within(self.database, async |client: &mut Client| {
            let tx = writing(client).await?;
            let Some(Managed {job, revision}) = read_job(&tx, app, &user.id, id).await? else { return Ok(Decision::Missing) };
            let next = revision.next().ok_or_else(|| DbError::unexpected("a Job's revision"))?;
            // Keep a claim even when paused or cancelled. The old worker
            // still occupies a place until it ends or its lease expires.
            match (action, job.state) {
                // Once a one-off has started, a later resume could replay
                // an effect that already succeeded. Cancellation is final.
                (Action::Pause, State::Running) if job.every_seconds.is_none() => {
                    return Ok(Decision::Invalid);
                }
                (Action::Pause, State::Queued | State::Running) => {
                    // A paused Job needs no authority recheck. Keep a
                    // pending retry's original due time there until resume.
                    tx.execute(
                        "UPDATE jobs SET state=$2, next_at=NULL, reason=NULL,
                          check_after=CASE WHEN retry THEN next_at END,
                          revision=$3 WHERE id=$1",
                        &[&id.as_str(), &State::Paused, &next.stored()],
                    ).await?;
                }
                (Action::Resume, State::Paused | State::Blocked) => {
                    // v0.1.8 could block an interrupted final attempt.
                    if job.every_seconds.is_none()
                        && job.last_run.as_ref().is_some_and(|run| run.attempt.next().is_none())
                    {
                        return Ok(Decision::Invalid);
                    }
                    if !authority.live(&tx, &user.id).await? || !self.admits(app, user, &job.name) { return Ok(Decision::NotAllowed); }
                    let binding = authority.binding(user);
                    let delay = job.every_seconds.map_or(Interval(Duration::ZERO), Every::interval);
                    // v0.1.8 discarded the due time on pause. Such a retry
                    // is eligible now, even for a recurring Job.
                    tx.execute(
                        "UPDATE jobs SET state=$2, reason=NULL, check_after=NULL,
                          next_at=CASE WHEN state=$8 AND retry THEN coalesce(check_after, clock_timestamp())
                                       ELSE clock_timestamp() + $3::interval END,
                          revision=$7, tool_digest=$4, session_id=$5, stand_in_groups=$6
                         WHERE id=$1",
                        &[&id.as_str(), &State::Queued, &delay, &binding.digest, &binding.session, &binding.groups,
                          &next.stored(), &State::Paused],
                    ).await?;
                }
                (Action::Cancel, State::Queued | State::Running | State::Paused | State::Blocked) => {
                    tx.execute(
                        "UPDATE jobs SET state=$2, next_at=NULL, check_after=NULL, reason=NULL, ended_at=clock_timestamp(),
                          revision=$3, tool_digest=NULL, session_id=NULL, stand_in_groups=NULL,
                          payload_json=NULL WHERE id=$1",
                        &[&id.as_str(), &State::Cancelled, &next.stored()],
                    ).await?;
                    trim(&tx, app, &user.id).await?;
                }
                _ => return Ok(Decision::Invalid),
            }
            let changed = read_job(&tx, app, &user.id, id).await?.ok_or_else(|| DbError::unexpected("the changed Job"))?;
            tx.commit().await?;
            Ok(Decision::Accepted(changed.job))
        }).await
    }
}
