//! A measurement, not a check: what a prepared statement saves on one
//! connection (`cargo test -p vibe --lib prepared_measure -- --ignored`; it
//! writes `target/prepared-measure.txt`). The statement is
//! `tool_credentials::user_of`'s.

use std::time::{Duration, Instant};

use tokio_postgres::types::ToSql;

use super::{PlatformDatabase, testing};

const USER_OF: &str = "SELECT user_id, groups,
        from_sign_in
        AND renewed_at + $2::interval <= now() AS due
 FROM tool_credentials
 WHERE digest = $1 AND expires_at > now()
   AND (from_sign_in OR $3)";

const CALLS: usize = 5000;

/// Where the numbers are written (`target/` of the workspace).
const OUTPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/prepared-measure.txt"
);

fn report(out: &mut String, label: &str, mut each: Vec<Duration>) {
    each.sort();
    let total: Duration = each.iter().sum();
    let at = |per_cent: usize| {
        each.get(each.len().saturating_mul(per_cent) / 100)
            .copied()
            .unwrap_or_default()
    };
    out.push_str(&format!(
        "{label}: n={} mean={:?} p50={:?} p99={:?}\n",
        each.len(),
        total / u32::try_from(each.len()).unwrap_or(1),
        at(50),
        at(99)
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; needs the harness's Postgres"]
async fn prepared_measure() {
    let database = PlatformDatabase::open(&testing::fresh_address(), &testing::limits())
        .await
        .unwrap();
    database
        .pool()
        .run(async |client| {
            let digest = [7u8; 32];
            let digest = digest.as_slice();
            let renewal = crate::calendar::Interval(Duration::from_secs(60));
            let unchecked = false;
            let params: [&(dyn ToSql + Sync); 3] = [&digest, &renewal, &unchecked];
            let prepared = client.unprepared().prepare(USER_OF).await?;
            for _ in 0..500 {
                client.unprepared().query_opt(USER_OF, &params).await?;
                client.unprepared().query_opt(&prepared, &params).await?;
                client.query_opt(USER_OF, &params).await?;
            }
            let mut out = String::new();
            for round in 0..2 {
                let mut unprepared = Vec::with_capacity(CALLS);
                let mut cached = Vec::with_capacity(CALLS);
                for _ in 0..CALLS {
                    let start = Instant::now();
                    client.unprepared().query_opt(USER_OF, &params).await?;
                    unprepared.push(start.elapsed());
                }
                for _ in 0..CALLS {
                    let start = Instant::now();
                    client.unprepared().query_opt(&prepared, &params).await?;
                    cached.push(start.elapsed());
                }
                let mut through = Vec::with_capacity(CALLS);
                for _ in 0..CALLS {
                    let start = Instant::now();
                    client.query_opt(USER_OF, &params).await?;
                    through.push(start.elapsed());
                }
                out.push_str(&format!("round {round}\n"));
                report(&mut out, "unprepared (&str)", unprepared);
                report(&mut out, "prepared once  ", cached);
                report(&mut out, "platform_db::Client::query_opt", through);
            }
            std::fs::write(OUTPUT, out).unwrap();
            Ok(())
        })
        .await
        .unwrap();
}
