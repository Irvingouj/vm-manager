//! A claim reserves a place before renewal. Only `begin` spends an
//! attempt. The random lease fences recovery; revision fences management.

use super::*;

pub(crate) const LEASE: Duration = Duration::from_secs(20);

pub(crate) enum ResultOfRun {
    Succeeded,
    Failed,
    Blocked(Reason),
    Later(Option<Reason>),
}

struct Fence {
    id: String,
    lease: String,
    revision: i64,
}

pub(crate) struct Claim {
    fence: Fence,
    pub application: ApplicationName,
    pub user: UserId,
    pub authority: Authority,
    pub groups: Vec<String>,
    pub event: Arc<Event>,
    every: Option<Every>,
}

/// The occurrence as scheduled by Postgres, shared by the claim and the
/// Request runner. The schedule is unrelated to the execution deadline.
pub(crate) struct Event {
    id: String,
    pub name: JobName,
    attempt: i32,
    scheduled: Timestamp,
    payload_json: String,
}

impl Event {
    pub(crate) fn wire(&self) -> JobEvent {
        // The engine request owns its bounded copy independently of the
        // lease, which stays with the worker for renewal and completion.
        JobEvent {
            id: self.id.clone(),
            name: self.name.clone(),
            attempt: self.attempt,
            scheduled: self.scheduled.text(),
            payload_json: self.payload_json.clone(),
        }
    }
}

/// Both recovery and a new claim read a locked row. A damaged Job must
/// settle under the same lock, or this row would win every due selection.
enum Candidate {
    Ready(Claim),
    Damaged(Fence),
}

impl FromRow for Candidate {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let fence = Fence {
            id: column(row, "id")?,
            lease: column(row, "lease")?,
            revision: column(row, "revision")?,
        };
        let Ok(name) = JobName::new(column(row, "name")?) else {
            return Ok(Self::Damaged(fence));
        };
        let Ok(every) = Every::optional(column(row, "every_seconds")?) else {
            return Ok(Self::Damaged(fence));
        };
        let (authority, groups) = match (
            column::<Option<i64>>(row, "session_id")?,
            column::<Option<Vec<u8>>>(row, "tool_digest")?,
            column::<Option<Vec<String>>>(row, "stand_in_groups")?,
        ) {
            (Some(id), None, None) => (Authority::Session(id), Vec::new()),
            (None, Some(bytes), None) => {
                let digest = bytes
                    .try_into()
                    .map_err(|_| DbError::unexpected("a Job's digest"))?;
                (Authority::Tool(Digest::stored(digest)), Vec::new())
            }
            (None, None, Some(groups)) => (Authority::StandIn, groups),
            _ => return Err(DbError::unexpected("a Job's sign-in")),
        };
        Ok(Self::Ready(Claim {
            fence,
            application: column(row, "application")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a Job's User"))?,
            authority,
            groups,
            every,
            event: Arc::new(Event {
                id: column(row, "occurrence")?,
                attempt: column(row, "number")?,
                scheduled: column(row, "scheduled")?,
                name,
                payload_json: column(row, "payload_json")?,
            }),
        }))
    }
}

impl Candidate {
    async fn checked(self, tx: &Transaction<'_>) -> Result<Option<Claim>, DbError> {
        match self {
            Self::Ready(claim) => Ok(Some(claim)),
            Self::Damaged(fence) => {
                tx.execute(
                    "UPDATE jobs SET state=$4, reason=$5, next_at=NULL, check_after=NULL,
                       lease=NULL, lease_until=NULL, outcome=CASE WHEN outcome=$6 THEN $4 ELSE outcome END
                     WHERE id=$1 AND lease=$2 AND revision=$3",
                    &[&fence.id, &fence.lease, &fence.revision, &State::Blocked, &Reason::Access, &State::Running],
                ).await?;
                Ok(None)
            }
        }
    }
}

impl Claim {
    pub(crate) async fn take(database: &PlatformDatabase) -> Result<Option<Self>, DbError> {
        within(database, async |client: &mut Client| {
            // The common idle path takes no lock and writes nothing.
            if client.query_opt(
                "SELECT 1 AS waiting WHERE
                    EXISTS (SELECT FROM jobs WHERE next_at <= now() AND lease IS NULL
                            AND (check_after IS NULL OR check_after <= now()))
                 OR EXISTS (SELECT FROM jobs WHERE lease_until <= now())
                 OR EXISTS (SELECT FROM jobs WHERE ended_at <= now() - $1::interval)",
                &[&KEEP],
            ).await?.is_none() { return Ok(None); }
            let tx = writing(client).await?;
            tx.execute(
                "DELETE FROM jobs WHERE seq IN (SELECT j.seq FROM jobs j
                    WHERE j.ended_at <= now() - $1::interval ORDER BY j.ended_at LIMIT 128)",
                &[&KEEP],
            ).await?;
            // Recover one interrupted worker per turn. A crash after
            // begin counts as a failed attempt, even on the final try.
            if let Some(row) = tx.query_opt(
                "SELECT id, lease, revision, application, user_id, tool_digest, session_id, stand_in_groups,
                        every_seconds, run_id AS occurrence, attempt AS number, scheduled_at AS scheduled, name, payload_json
                 FROM jobs j WHERE lease_until <= now() AND state=$1
                 ORDER BY j.lease_until LIMIT 1 FOR UPDATE",
                &[&State::Running],
            ).await? && let Some(claim) = Candidate::from_row(&row)?.checked(&tx).await? {
                claim.complete(&tx, ResultOfRun::Failed).await?;
            }
            tx.execute(
                "UPDATE jobs SET lease=NULL, lease_until=NULL, reason=NULL,
                    outcome=CASE WHEN outcome=$1 THEN $2 ELSE outcome END
                 WHERE lease_until <= now() AND state<>$1",
                &[&State::Running, &State::Failed],
            ).await?;
            let (Ok(lease), Ok(run)) = (crate::random::uuid(), crate::random::uuid()) else { return Ok(None) };
            let row = tx.query_opt(
                "UPDATE jobs SET lease=$1, lease_until=clock_timestamp() + $2::interval, check_after=NULL
                 WHERE seq=(SELECT j.seq FROM jobs j WHERE j.state=$3 AND j.lease IS NULL AND j.next_at <= now()
                             AND (j.check_after IS NULL OR j.check_after <= now())
                             ORDER BY j.next_at, j.seq LIMIT 1 FOR UPDATE)
                   AND (SELECT count(*) FROM jobs WHERE lease_until IS NOT NULL) < 4
                 RETURNING id, lease, revision, application, user_id, tool_digest, session_id, stand_in_groups,
                           every_seconds, name, payload_json,
                           CASE WHEN retry THEN run_id ELSE $4 END AS occurrence,
                           CASE WHEN retry THEN attempt+1 ELSE 1 END AS number,
                           CASE WHEN retry THEN scheduled_at ELSE next_at END AS scheduled",
                &[&lease.to_string(), &Interval(LEASE), &State::Queued, &run.to_string()],
            ).await?;
            let claim = match row {
                Some(row) => Candidate::from_row(&row)?.checked(&tx).await?,
                None => None,
            };
            tx.commit().await?;
            Ok(claim)
        }).await
    }

    pub(crate) async fn begin(
        &self,
        database: &PlatformDatabase,
        request: &str,
    ) -> Result<bool, DbError> {
        within(database, async |client: &mut Client| {
            let tx = client.transaction().await?;
            tx.batch_execute(platform_db::statement_timeout(WAIT).sql()).await?;
            if !self.authority.live(&tx, &self.user).await? {
                return Ok(false);
            }
            let begun = tx.execute(
                "UPDATE jobs SET state=$4, run_id=$5, attempt=$6, request=$7, outcome=$4, reason=NULL,
                  scheduled_at=CASE WHEN retry THEN scheduled_at ELSE next_at END, retry=false, next_at=NULL
                 WHERE id=$1 AND lease=$2 AND revision=$3 AND lease_until > clock_timestamp()",
                &[&self.fence.id, &self.fence.lease, &self.fence.revision, &State::Running, &self.event.id, &self.event.attempt, &request],
            ).await? == 1;
            tx.commit().await?;
            Ok(begun)
        }).await
    }

    pub(crate) async fn extend(&self, database: &PlatformDatabase) -> Result<bool, DbError> {
        within(database, async |client: &mut Client| {
            Ok(client
                .execute(
                    "UPDATE jobs SET lease_until=clock_timestamp() + $3::interval
                 WHERE id=$1 AND lease=$2 AND lease_until > clock_timestamp()",
                    &[&self.fence.id, &self.fence.lease, &Interval(LEASE)],
                )
                .await?
                == 1)
        })
        .await
    }

    pub(crate) async fn finish(
        &self,
        database: &PlatformDatabase,
        result: ResultOfRun,
    ) -> Result<(), DbError> {
        within(database, async |client: &mut Client| {
            let tx = writing(client).await?;
            if tx.query_opt(
                // If begin committed but its answer was lost, leave its
                // running lease for recovery rather than erasing an attempt.
                "SELECT id FROM jobs WHERE id=$1 AND lease=$2 AND lease_until > clock_timestamp()
                   AND (NOT $3 OR state<>$4) FOR UPDATE",
                &[&self.fence.id, &self.fence.lease, &matches!(result, ResultOfRun::Later(_)), &State::Running],
            ).await?.is_some() {
                self.complete(&tx, result).await?;
            }
            tx.commit().await?;
            Ok(())
        })
        .await
    }

    async fn complete(&self, tx: &Transaction<'_>, result: ResultOfRun) -> Result<(), DbError> {
        // A transient authority outage is not a dispatch. Preserve the
        // original occurrence and try validating it later.
        let mut retry = false;
        let mut delay = None;
        let mut reason = None;
        let mut outcome = None;
        let state = match result {
            ResultOfRun::Later(why) => {
                reason = why;
                State::Queued
            }
            ResultOfRun::Blocked(why) => {
                reason = Some(why);
                outcome = Some(State::Blocked);
                State::Blocked
            }
            ResultOfRun::Succeeded => {
                outcome = Some(State::Succeeded);
                if let Some(period) = self.every {
                    delay = Some(period.interval());
                    State::Queued
                } else {
                    State::Succeeded
                }
            }
            ResultOfRun::Failed => {
                outcome = Some(State::Failed);
                if self.event.attempt < 3 {
                    retry = true;
                    delay = Some(Interval(Duration::from_secs(if self.event.attempt == 1 {
                        1
                    } else {
                        5
                    })));
                    State::Queued
                } else {
                    reason = Some(Reason::Failure);
                    State::Failed
                }
            }
        };
        let terminal = matches!(state, State::Succeeded | State::Failed);
        // A changed revision leaves only the observed outcome and the
        // worker's place to settle. Never revive a cancelled or paused Job.
        let written = tx.execute(
            "UPDATE jobs SET lease=NULL, lease_until=NULL, state=$4, reason=$5,
               check_after=CASE WHEN $8::text IS NULL THEN clock_timestamp() + $13::interval END,
               next_at=CASE WHEN $6::interval IS NULL AND $4=$7 THEN next_at ELSE clock_timestamp() + $6::interval END,
               retry=CASE WHEN $8::text IS NULL OR $4=$9 THEN retry ELSE $10 END,
               outcome=CASE WHEN outcome=$11 THEN $8 ELSE outcome END,
               ended_at=CASE WHEN $12 THEN clock_timestamp() END,
               payload_json=CASE WHEN NOT $12 THEN payload_json END,
               stand_in_groups=CASE WHEN NOT $12 THEN stand_in_groups END,
               session_id=CASE WHEN NOT $12 THEN session_id END,
               tool_digest=CASE WHEN NOT $12 THEN tool_digest END
             WHERE id=$1 AND lease=$2 AND revision=$3",
            &[&self.fence.id, &self.fence.lease, &self.fence.revision, &state, &reason, &delay, &State::Queued,
              &outcome, &State::Blocked, &retry, &State::Running, &terminal, &Interval(Duration::from_secs(5))],
        ).await?;
        if written == 0 {
            tx.execute(
                "UPDATE jobs SET lease=NULL, lease_until=NULL, outcome=CASE WHEN outcome=$3 THEN $4 ELSE outcome END
                 WHERE id=$1 AND lease=$2",
                &[&self.fence.id, &self.fence.lease, &State::Running, &outcome],
            ).await?;
        } else if terminal {
            trim(tx, &self.application, &self.user).await?;
        }
        Ok(())
    }
}
