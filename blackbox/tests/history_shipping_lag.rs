//! A read of `history` that waits for a shipment holds no place while it
//! waits (CONTRACT.md, "An Application's share of the operations under way"
//! and the program's 256 operations at once: "neither of the program's nor
//! of its Application's share ... a hundred requests of one Application that
//! each write a row and read its history while the shipping lags are all
//! answered (or ended at the read's `time` limit), their writes are served
//! meanwhile, and no other Application waits for them").
//!
//! The shipping is made to lag well past the 5 seconds an operation waits
//! for a place, whatever the machine's speed: the relay's rate is measured
//! first (a probe of 30,000 rows, timed from its answer until `vm.outbox` is
//! empty), and the outbox is filled with about 7.5 seconds of it, under the
//! read's `time` limit of 10 seconds. While it ships, 100 requests of
//! `board`, begun 20 ms apart, each write a row of their own and read that
//! row's history; every 250 ms a plain statement (`select 1`) of `board`
//! and one of another Application (`ledger`) are each timed.

use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::history::{APP, history_standard, installed, wait_shipped_within};
use blackbox::history_op::history_call;
use blackbox::history_shipping::execute_long;
use blackbox::own_database::{Own, own_execute};
use blackbox::people::alice;
use blackbox::records::event;
use blackbox::wait;
use serde_json::{Value, json};

const OTHER: &str = "ledger";
const READERS: usize = 100;

/// How long one plain statement of `application` took, and its answer.
fn plain(own: &Own, application: &str) -> (Duration, Value) {
    let started = Instant::now();
    let (_, answers) = own.run_body(
        &alice(),
        application,
        &json!({ "calls": [own_execute("user", "select 1")] }),
        Duration::from_secs(30),
    );
    (started.elapsed(), answers[0].clone())
}

/// Red now: the probe shipped at about 50,000 rows a second, so 377,188
/// rows were put in the outbox; readers 64 to 99 had their writes answered
/// `unavailable` (36), 3 of 16 plain statements were slow or not `ok`, and
/// the log had `share-full` `operations` (run 2026-12-04, u0).
#[test]
fn reads_waiting_for_a_lagging_shipment_hold_no_place_and_writes_and_others_are_served() {
    let (own, db) = installed();
    own.install(OTHER, &history_standard());
    let probe = execute_long(
        &own,
        APP,
        "insert into things (title) select 'probe-' || g from generate_series(1, 30000) g",
    );
    wait_shipped_within(&db, Duration::from_secs(120));
    let probe_took = probe.elapsed().max(Duration::from_millis(1));
    let rate = 30_000.0 / probe_took.as_secs_f64();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a positive count of rows, clamped"
    )]
    let rows = ((rate * 7.5) as u64).clamp(60_000, 1_500_000);
    let records_before = own.vm.records().len();
    let answered = execute_long(
        &own,
        APP,
        &format!("insert into things (title) select 'lag-' || g from generate_series(1, {rows}) g"),
    );
    let start = Instant::now();
    let (results, plains) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..READERS)
            .map(|k| {
                let own = &own;
                scope.spawn(move || {
                    let at = Duration::from_millis(20) * u32::try_from(k).unwrap();
                    if let Some(wait) = at.checked_sub(start.elapsed()) {
                        std::thread::sleep(wait);
                    }
                    let id = 900_000 + k;
                    let (_, answers) = own.run_body(
                        &User::new(&format!("reader-{k}")),
                        APP,
                        &json!({ "calls": [
                            own_execute("user", &format!("insert into things (id, title) values ({id}, 'lag-reader-{k}')")),
                            history_call("user", "public", "things", &json!({ "key": { "id": id } })),
                        ] }),
                        Duration::from_secs(60),
                    );
                    (k, answers[0].clone(), answers[1].clone())
                })
            })
            .collect();
        let mut plains = Vec::new();
        wait::forever(Duration::from_millis(250), || {
            if handles
                .iter()
                .all(std::thread::ScopedJoinHandle::is_finished)
            {
                return Some(());
            }
            plains.push((APP, plain(&own, APP)));
            plains.push((OTHER, plain(&own, OTHER)));
            None
        });
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        (results, plains)
    });
    let mut wrong = Vec::new();
    let mut ok = 0;
    let mut time = 0;
    for (k, write, read) in &results {
        if write.get("ok").is_none() {
            wrong.push(format!("  reader {k}'s write: {write}"));
        }
        let id = 900_000 + k;
        if let Some(changes) = read["ok"]["changes"].as_array() {
            if changes.len() == 1 && changes[0]["key"] == json!({ "id": id }) {
                ok += 1;
            } else {
                wrong.push(format!(
                    "  reader {k}'s read: `ok` without its own row: {read}"
                ));
            }
        } else if read["error"]["kind"] == "limit" && read["error"]["limit"] == "time" {
            time += 1;
        } else {
            wrong.push(format!("  reader {k}'s read: {read}"));
        }
    }
    let slow: Vec<String> = plains
        .iter()
        .filter(|(_, (took, answer))| {
            *took > Duration::from_millis(500) || answer.get("ok").is_none()
        })
        .map(|(application, (took, answer))| format!("  {application}: {took:?} {answer}"))
        .collect();
    let crowded: Vec<Value> = own.vm.records()[records_before..]
        .iter()
        .filter(|r| matches!(event(r), "share-full" | "operations-busy"))
        .cloned()
        .collect();
    println!(
        "lag: the probe of 30,000 rows shipped in {probe_took:?} ({rate:.0} a second); {rows} rows answered {:?} before the first reader; {ok} reads `ok`, {time} ended at `time`, {} wrong; {} plain statements, {} slow or not `ok`; {} share-full/operations-busy records; all done {:?} after the first began",
        start.duration_since(answered),
        wrong.len(),
        plains.len(),
        slow.len(),
        crowded.len(),
        start.elapsed()
    );
    assert!(
        wrong.is_empty(),
        "every write `ok` and every read its own row or ended at `time`:\n{}",
        wrong.join("\n")
    );
    assert!(
        slow.is_empty(),
        "every plain statement of {APP} and of {OTHER} answered `ok` within 500 ms meanwhile:\n{}",
        slow.join("\n")
    );
    assert!(
        plains.len() >= 8,
        "the harness's own check: plain statements were made while the readers ran ({})",
        plains.len()
    );
    assert!(
        crowded.is_empty(),
        "no `share-full` and no `operations-busy` record: {crowded:?}"
    );
    wait_shipped_within(&db, Duration::from_secs(300));
}
