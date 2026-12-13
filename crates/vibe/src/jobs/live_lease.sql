-- The Job id is $1 and the worker lease id is $2. Postgres can evaluate a
-- WHERE predicate before waiting for the row. Keep the clock check
-- outside the locking query so it sees time after the wait.
WITH locked AS MATERIALIZED (
    SELECT seq, state, revision, lease_until
    FROM jobs WHERE id=$1 AND lease=$2 FOR UPDATE
), held AS (
    SELECT seq, state, revision FROM locked WHERE lease_until > clock_timestamp()
)
