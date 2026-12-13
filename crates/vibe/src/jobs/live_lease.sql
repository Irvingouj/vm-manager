-- The Job id is $1 and the worker lease id is $2. Postgres can evaluate a
-- WHERE predicate before waiting for the row. Keep the clock check
-- outside the locking query so it sees time after the wait.
WITH locked AS MATERIALIZED (
    SELECT seq, state, revision, lease_until, every_seconds, next_at, check_after, ended_at,
           reason, retry, run_id, attempt, request, outcome, scheduled_at
    FROM jobs WHERE id=$1 AND lease=$2 FOR UPDATE
), observed AS MATERIALIZED (
    SELECT locked.*, clock_timestamp() AS checked_at FROM locked
), held AS (
    SELECT * FROM observed WHERE lease_until > checked_at
)
