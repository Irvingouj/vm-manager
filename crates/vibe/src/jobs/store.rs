//! The durable Jobs queue. The model supplies all scheduling decisions.
//! Postgres supplies the clock, capacity checks and short atomic writes.

mod delivery;

pub(crate) use delivery::{CheckedDispatch, Claim, Dispatch, Start};

use std::sync::Arc;
use std::time::Duration;

use tokio_postgres::Row;

use super::model::{Occupancy, Stored, Workflow};
use super::{Action, Authority, Decision, Every, Job, List, Queue, Run, State, Submit};
use super::{Management, OneOff};
use crate::api_login::SignedInWith;
use crate::calendar::{Interval, Timestamp};
use crate::job_id::{AttemptNumber, JobId, LeaseId, Revision, RunId};
use crate::opening::{self, Opened};
use crate::platform_db::{self, Client, DbError, FromRow, PlatformDatabase, Transaction, column};
use crate::registry::{ApplicationName, Registry, Stop};
use crate::request_id::RequestId;
use crate::resource_name::JobName;
use crate::user::{GroupsRead, ProviderGroup, User, UserId};

const WAIT: Duration = Duration::from_secs(5);
const KEEP: Interval = Interval(Duration::from_secs(7 * 24 * 3600));

/// Exactly one reference per live row. Only a stand-in keeps Groups here.
struct Binding<'a> {
    digest: Option<&'a [u8]>,
    session: Option<i64>,
    groups: Option<&'a [String]>,
}

/// The row lock protects the observed expiry and membership through commit.
/// Return the Groups themselves only if a renewal changed them while we waited.
struct LockedAuthority {
    expires_at: Option<Timestamp>,
    changed: Option<Membership>,
}

struct Membership {
    groups: Vec<String>,
    read: GroupsRead,
}

impl FromRow for LockedAuthority {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let groups: Option<Vec<String>> = column(row, "changed")?;
        let read = column(row, "groups_read")?;
        Ok(Self {
            expires_at: Some(column(row, "expires_at")?),
            changed: groups.map(|groups| Membership { groups, read }),
        })
    }
}

impl LockedAuthority {
    fn current(self, user: &User) -> std::borrow::Cow<'_, User> {
        match self.changed {
            None => std::borrow::Cow::Borrowed(user),
            Some(Membership { groups, read }) => {
                // Only a concurrent renewal needs a new User. Keep the original
                // id and compare sharing against the newly committed Groups.
                std::borrow::Cow::Owned(
                    User::new(user.id.clone(), ProviderGroup::all(groups)).read_as(read),
                )
            }
        }
    }
}

impl Authority {
    /// Lock the binding against sign-out and renewal through commit.
    /// Expiry is checked at the decision, after any further lock waits.
    async fn lock(
        self,
        tx: &Transaction<'_>,
        user: &User,
    ) -> Result<Option<LockedAuthority>, DbError> {
        let row = match self {
            Self::StandIn => {
                return Ok(Some(LockedAuthority {
                    expires_at: None,
                    changed: None,
                }));
            }
            Self::Tool(digest) => {
                tx.query_opt(
                    "SELECT expires_at, groups_read,
                        CASE WHEN groups <> $3 OR groups_read <> $4 THEN groups END AS changed
                     FROM tool_credentials WHERE digest=$1 AND user_id=$2 FOR SHARE",
                    &[
                        &digest.bytes().as_slice(),
                        &user.id.as_str(),
                        &user.groups,
                        &user.groups_read,
                    ],
                )
                .await?
            }
            Self::Session(id) => {
                tx.query_opt(
                    "SELECT ends_at AS expires_at, groups_read,
                        CASE WHEN groups <> $3 OR groups_read <> $4 THEN groups END AS changed
                     FROM sessions WHERE id=$1 AND user_id=$2 FOR SHARE",
                    &[&id, &user.id.as_str(), &user.groups, &user.groups_read],
                )
                .await?
            }
        };
        row.as_ref().map(LockedAuthority::from_row).transpose()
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

struct Observed {
    workflow: Workflow,
    revision: Revision,
    now: Timestamp,
}

impl FromRow for Observed {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let stored = Stored {
            state: column(row, "state")?,
            every: Every::optional(column(row, "every_seconds")?)
                .map_err(|_| DbError::unexpected("a Job's interval"))?,
            next_at: column(row, "next_at")?,
            check_after: column(row, "check_after")?,
            ended_at: column(row, "ended_at")?,
            reason: column(row, "reason")?,
            occupancy: if column(row, "occupied")? {
                Occupancy::Held
            } else {
                Occupancy::Free
            },
            retry: column(row, "retry")?,
            last: History::from_row(row)?.read()?,
            scheduled_at: column(row, "scheduled_at")?,
        };
        Ok(Self {
            workflow: Workflow::restore(stored)
                .map_err(|_| DbError::unexpected("a Job's schedule"))?,
            revision: Revision::new(column(row, "revision")?)
                .ok_or_else(|| DbError::unexpected("a Job's revision"))?,
            now: column(row, "observed")?,
        })
    }
}

impl History {
    fn read(self) -> Result<Option<Run>, DbError> {
        match self {
            Self::Empty => Ok(None),
            Self::Last(run) => Ok(Some(run)),
            Self::Damaged => Err(DbError::unexpected("a Job's last run")),
        }
    }
}

impl FromRow for Job {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        column::<Option<String>>(row, "lease")?
            .map(LeaseId::try_from)
            .transpose()
            .map_err(|_| DbError::unexpected("a Job's lease"))?;
        Revision::new(column(row, "revision")?)
            .ok_or_else(|| DbError::unexpected("a Job's revision"))?;
        let job = Self {
            id: JobId::try_from(column::<String>(row, "id")?)
                .map_err(|_| DbError::unexpected("a Job's id"))?,
            name: column(row, "name")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a Job's User"))?,
            state: column(row, "state")?,
            next_at: column(row, "next_at")?,
            every_seconds: Every::optional(column(row, "every_seconds")?)
                .map_err(|_| DbError::unexpected("a Job's interval"))?,
            last_run: History::from_row(row)?.read()?,
            reason: column(row, "reason")?,
        };
        Ok(job)
    }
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

/// Hold the Application through insertion so deletion sees every committed Job.
async fn lock_application(
    tx: &Transaction<'_>,
    app: &ApplicationName,
) -> Result<Option<i64>, DbError> {
    let row = tx
        .query_opt(
            "SELECT id FROM applications WHERE name = $1 AND expires_at IS NULL FOR SHARE",
            &[&app.as_str()],
        )
        .await?;
    row.as_ref().map(|row| column(row, "id")).transpose()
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

fn valid_payload(payload: &str) -> bool {
    payload.len() <= 16 * 1024 && crate::open::whole_json(payload.as_bytes()).is_ok()
}

/// Only a Job declared by the Version that ran can reach the queue.
pub(crate) struct Enqueue {
    opened: Arc<Opened>,
    input: OneOff,
}

impl OneOff {
    pub(crate) fn authorize(self, opened: &Arc<Opened>) -> Option<Enqueue> {
        opened
            .subject()
            .declared()
            .jobs
            .contains(&self.name)
            .then(|| Enqueue {
                opened: Arc::clone(opened),
                input: self,
            })
    }
}

impl Enqueue {
    pub(crate) fn stopped(&self) -> bool {
        self.opened.stop().is_stopped()
    }
}

enum Applicant<'a> {
    Management(Management<'a>),
    Foreground(&'a Opened),
}

impl Applicant<'_> {
    fn application(&self) -> &ApplicationName {
        match self {
            Self::Management(login) => login.application,
            Self::Foreground(opened) => opened.subject().application(),
        }
    }

    fn user(&self) -> &User {
        match self {
            Self::Management(login) => &login.caller.record().user,
            Self::Foreground(opened) => opened.subject().user(),
        }
    }

    fn authority(&self) -> Authority {
        match self {
            Self::Management(login) => match login.caller.record().with {
                SignedInWith::ToolCredential(digest) => Authority::Tool(digest),
                SignedInWith::Otherwise => Authority::StandIn,
            },
            Self::Foreground(opened) => match opened.binding() {
                opening::BrowserBinding::Session(id) => Authority::Session(*id),
                opening::BrowserBinding::StandIn => Authority::StandIn,
            },
        }
    }

    fn stop(&self) -> Option<&Arc<Stop>> {
        match self {
            Self::Management(_) => None,
            Self::Foreground(opened) => Some(opened.stop()),
        }
    }

    fn admits(&self, registry: &Registry, user: &User, job: &JobName) -> bool {
        opening::current(registry, self.application(), user, self.stop())
            .is_ok_and(|serving| serving.declared.jobs.contains(job))
    }
}

impl Queue<'_> {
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
        management: Management<'_>,
        input: Submit,
    ) -> Result<Decision, DbError> {
        self.insert(Applicant::Management(management), input).await
    }

    pub(crate) async fn enqueue(&self, offer: Enqueue) -> Result<Decision, DbError> {
        let Enqueue { opened, input } = offer;
        self.insert(
            Applicant::Foreground(&opened),
            Submit {
                name: input.name,
                payload_json: input.payload_json,
                every_seconds: None,
            },
        )
        .await
    }

    async fn insert(&self, applicant: Applicant<'_>, input: Submit) -> Result<Decision, DbError> {
        let app = applicant.application();
        let user = applicant.user();
        let authority = applicant.authority();
        if !valid_payload(&input.payload_json) {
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
        within(self.database, async |client: &mut Client| {
            let tx = writing(client).await?;
            let Some(locked) = authority.lock(&tx, user).await? else {
                return Ok(Decision::NotAllowed);
            };
            let Some(application_id) = lock_application(&tx, app).await? else {
                return Ok(Decision::NotAllowed);
            };
            let clock = tx.query_one("SELECT clock_timestamp() AS observed", &[]).await?;
            let now = column(&clock, "observed")?;
            if locked.expires_at.is_some_and(|expiry| expiry <= now) || !applicant.admits(self.registry, &locked.current(user), &input.name) {
                return Ok(Decision::NotAllowed);
            }
            let workflow = Workflow::new(input.every_seconds, now)
                .map_err(|_| DbError::unexpected("a Job's first deadline"))?;
            let inserted = tx.query_opt(
                "INSERT INTO jobs (id, application, user_id, name, payload_json, tool_digest,
                                   session_id, stand_in_groups, every_seconds, state, next_at, application_id)
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12
                 WHERE (SELECT count(*) < 10000
                        AND count(*) FILTER (WHERE application=$2) < 1000
                        AND count(*) FILTER (WHERE application=$2 AND user_id=$3) < 100
                        FROM jobs WHERE ended_at IS NULL)
                 RETURNING id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt,
                           request, outcome, lease, revision",
                &[&id.as_str(), &app.as_str(), &user.id.as_str(), &input.name.as_str(),
                  &input.payload_json, &binding.digest, &binding.session, &binding.groups,
                  &stored, &workflow.state(), &workflow.next_at(), &application_id],
            ).await?;
            let Some(row) = inserted else { return Ok(Decision::Full) };
            let job = Job::from_row(&row)?;
            // INSERT can wait too. A stopped foreground request loses its
            // provisional write even if the same Version serves again.
            if applicant.stop().is_some_and(|stop| stop.is_stopped()) {
                return Ok(Decision::NotAllowed);
            }
            tx.commit().await?;
            Ok(Decision::Accepted(job))
        }).await
    }

    pub(crate) async fn change(
        &self,
        management: Management<'_>,
        id: &JobId,
        action: Action,
    ) -> Result<Decision, DbError> {
        let applicant = Applicant::Management(management);
        let app = applicant.application();
        let user = applicant.user();
        let authority = applicant.authority();
        within(self.database, async |client: &mut Client| {
            let tx = writing(client).await?;
            let Some(row) = tx.query_opt(
                "SELECT name, state, next_at, every_seconds, reason, run_id, attempt, request, outcome,
                        revision, scheduled_at, retry, ended_at, check_after, lease IS NOT NULL AS occupied,
                        clock_timestamp() AS observed
                 FROM jobs WHERE application=$1 AND user_id=$2 AND id=$3
                   AND (ended_at IS NULL OR ended_at > now() - $4::interval) FOR UPDATE",
                &[&app.as_str(), &user.id.as_str(), &id.as_str(), &KEEP],
            ).await? else { return Ok(Decision::Missing) };
            let observed = Observed::from_row(&row)?;
            let Ok(next) = observed.workflow.manage(action, observed.now) else {
                return Ok(Decision::Invalid);
            };
            let revision = observed.revision.next().ok_or_else(|| DbError::unexpected("a Job's revision"))?;
            // Only resume replaces the binding. The worker's reservation
            // survives any management write, even cancellation.
            let (binding, expires_at) = match action {
                Action::Resume => {
                    let Some(locked) = authority.lock(&tx, user).await? else {
                        return Ok(Decision::NotAllowed);
                    };
                    let expires_at = locked.expires_at;
                    if !applicant.admits(self.registry, &locked.current(user), &column(&row, "name")?) {
                        return Ok(Decision::NotAllowed);
                    }
                    (Some(authority.binding(user)), expires_at)
                }
                Action::Cancel | Action::Pause => (None, None),
            };
            // Both the Job and the sign-in are already locked.
            let changed = tx.query_opt(
                "UPDATE jobs SET state=$2, next_at=$3, check_after=$4, retry=$5, reason=$6,
                    ended_at=$7, revision=$8,
                    tool_digest=CASE WHEN $9 THEN tool_digest ELSE $10 END,
                    session_id=CASE WHEN $9 THEN session_id ELSE $11 END,
                    stand_in_groups=CASE WHEN $9 THEN stand_in_groups ELSE $12 END,
                    payload_json=CASE WHEN $7::timestamptz IS NULL THEN payload_json END
                 WHERE id=$1 AND ($13::timestamptz IS NULL OR $13 > clock_timestamp())
                 RETURNING id, name, user_id, state, next_at, every_seconds, reason, run_id, attempt,
                           request, outcome, lease, revision",
                &[&id.as_str(), &next.state(), &next.next_at(), &next.check_after(), &next.retry(), &next.reason(),
                  &next.ended_at(), &revision.stored(), &matches!(action, Action::Pause),
                  &binding.as_ref().and_then(|b| b.digest), &binding.as_ref().and_then(|b| b.session),
                  &binding.as_ref().and_then(|b| b.groups), &expires_at],
            ).await?;
            let Some(changed) = changed else { return Ok(Decision::NotAllowed) };
            let job = Job::from_row(&changed)?;
            if next.ended_at().is_some() {
                trim(&tx, app, &user.id).await?;
            }
            tx.commit().await?;
            Ok(Decision::Accepted(job))
        }).await
    }
}
