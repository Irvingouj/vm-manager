//! A running attempt and a pending retry belong to the deleted Application.

use std::time::Duration;

use blackbox::admin::{expire_board, platform_sql, start};
use blackbox::api::marked_bundle;
use blackbox::logs::{encode, page, wait_for_entry};
use blackbox::own_database::{Migration, OwnDatabase, literal, version_body_with_migrations};
use blackbox::people::alice;
use blackbox::{Api, Vm, assert_api_error, wait};
use serde_json::{Value, json};

const JOBS: &str = "/v1/applications/board/jobs";
const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(80);

fn install(vm: &Vm) -> OwnDatabase {
    let mut bundle = marked_bundle("board");
    // Record every attempt before holding the lease or failing. A replay
    // writes an extra row even if it fails or runs under a fresh request id.
    bundle.push_str(
        r#"
        globalThis.default.job = async event => {
          const kind = event.payload.kind;
          const marker = kind === 'hold' ? 'held' : kind === 'retry' ? 'failed' : 'fresh';
          const result = await env.VM.invoke('execute', {
            own: true, as: 'user', sql: `INSERT INTO effects(marker) VALUES ('${marker}')`
          });
          if (result.error) throw new Error('write failed');
          if (kind === 'retry') throw new Error('retry this attempt');
          if (kind === 'hold') await new Promise(resolve => setTimeout(resolve, 12000));
        };"#,
    );
    let migration = Migration::new(
        "0000_effects",
        &["CREATE TABLE effects (seq serial PRIMARY KEY, marker text NOT NULL);"],
    );
    let mut version = version_body_with_migrations(&bundle, &[], &[migration]);
    version["declared_access"]["jobs"] = json!(["digest"]);
    let owner = vm.api_as(&alice());
    owner.create_application("board").expect_status(201);
    owner
        .send_version_verified("board", &version)
        .expect_status(201);
    OwnDatabase::find(vm.platform(), "board").unwrap()
}

fn submit_digest(api: &Api<'_>, kind: &str, every_seconds: Option<u64>) -> String {
    let mut body = json!({"name":"digest", "payload_json":json!({"kind":kind}).to_string()});
    if let Some(interval) = every_seconds {
        body["every_seconds"] = json!(interval);
    }
    let job = api.post(JOBS, &body).expect_status(201).json();
    assert_eq!(job["every_seconds"], json!(every_seconds));
    job["id"].as_str().unwrap().to_owned()
}

fn attempt(api: &Api<'_>, id: &str, state: &str, number: u64) -> Value {
    wait::until("digest attempt", WAIT, POLL, || {
        let list = api.get(JOBS).expect_status(200).json();
        list["jobs"]
            .as_array()?
            .iter()
            .find(|j| j["id"] == id && j["state"] == state && j["last_run"]["attempt"] == number)
            .cloned()
    })
}

#[test]
fn neither_a_lease_nor_a_retry_can_dispatch_on_a_replacement() {
    let vm = start();
    let owner = vm.api_as(&alice());
    let old_db = install(&vm);
    // Wait for the first tick before starting the retry's five-second window.
    let held = submit_digest(&owner, "hold", Some(1));
    let effects = "SELECT marker FROM effects ORDER BY seq";
    let observer = old_db.superuser();
    assert!(wait::eventually_every(WAIT, POLL, || {
        observer.value(effects).as_deref() == Some("held")
    }));
    assert_eq!(attempt(&owner, &held, "running", 1)["every_seconds"], 1);
    let retry = submit_digest(&owner, "retry", None);
    let pending = attempt(&owner, &retry, "queued", 2);
    assert_eq!(pending["last_run"]["state"], "failed");
    let old_request = pending["last_run"]["request"].as_str().unwrap();
    assert_eq!(
        wait_for_entry(&owner, "board", old_request).0["status"],
        500
    );

    assert_eq!(old_db.column(effects), ["held", "failed", "failed"]);
    drop(observer);
    let sql = platform_sql(&vm);
    // Align the queued retry with the held attempt's lease and snapshot both
    // deadlines from the same statement.
    sql.batch(&format!(
        "CREATE TEMP TABLE deadlines AS
         WITH aligned AS (
           UPDATE jobs r
           SET next_at = h.lease_until
           FROM jobs h
           WHERE r.id={} AND h.id={}
             AND r.state='queued' AND r.attempt=2 AND r.next_at > now()
             AND h.state='running' AND h.lease IS NOT NULL AND h.lease_until > now()
             AND h.lease_until > r.next_at
           RETURNING r.next_at AS retry_due, h.lease_until AS lease_due
         )
         SELECT retry_due, lease_due FROM aligned",
        literal(&retry),
        literal(&held)
    ));
    assert_eq!(sql.value("SELECT count(*) FROM deadlines").unwrap(), "1");
    assert!(
        sql.value(
            "SELECT 1 FROM deadlines
             WHERE retry_due = lease_due AND now() < retry_due AND now() < lease_due"
        )
        .is_some(),
        "both aligned deadlines must be equal and in the future"
    );
    let old_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    expire_board(&vm, &sql);
    let new_db = install(&vm);
    let retired = format!(":{old_id}:board");
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM applications WHERE id={old_id} OR name='{retired}'"
        ))
        .as_deref(),
        Some("0"),
        "the expired Application row or a quarantined copy remains"
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM jobs WHERE application_id={old_id} OR application='{retired}'"
        ))
        .as_deref(),
        Some("0"),
        "the expired Application's Jobs remain"
    );
    assert!(
        sql.value("SELECT 1 FROM deadlines WHERE now() < retry_due AND now() < lease_due")
            .is_some()
    );
    assert_eq!(owner.get(JOBS).expect_status(200).json()["jobs"], json!([]));
    for id in [&held, &retry] {
        for action in ["resume", "pause", "cancel"] {
            let answer = owner.post(&format!("{JOBS}/{id}"), &json!({"action":action}));
            assert_api_error(&answer, 404, "not-found");
        }
    }
    assert!(new_db.column(effects).is_empty());
    let fresh = submit_digest(&owner, "fresh", None);
    let done = attempt(&owner, &fresh, "succeeded", 1);
    let request = done["last_run"]["request"].as_str().unwrap();
    assert_eq!(wait_for_entry(&owner, "board", request).0["status"], 204);
    let old_query = format!("?request={}", encode(old_request));
    assert!(page(&owner, "board", &old_query).entries.is_empty());

    let observer = new_db.superuser();
    // Watch through two more one-second ticks after both old deadlines.
    wait::until(
        "past the original retry, lease and ticks",
        WAIT,
        POLL,
        || {
            assert_eq!(observer.batch(effects), [vec![Some("fresh".to_owned())]]);
            sql.value(
                "SELECT 1 FROM deadlines
             WHERE now() > greatest(retry_due, lease_due) + interval '2 seconds'",
            )
        },
    );
    assert_eq!(
        owner.get(JOBS).expect_status(200).json()["jobs"],
        json!([done])
    );
    assert_eq!(new_db.column(effects), ["fresh"]);
}
