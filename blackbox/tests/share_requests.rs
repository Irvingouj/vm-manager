//! When the program has no room for one more request (CONTRACT.md,
//! "Limits per request: When the program has no room for one more
//! request"): the program serves 97 requests of Applications at once for
//! each engine thread (as many as the cores, at least 2, at most 8); one
//! Application's share is a half of that (the room divided by 2); a request
//! that finds no room is answered at once `503`, `retry-after: 1`,
//! `text/plain; charset=utf-8`, `Busy: try again shortly.` and a line end,
//! none of its code running; its `request` record says `503`, it has no log
//! entry and no `x-vm-limit`; `share-full` `requests` for the share (one a
//! minute), none for the program's room; its own share first; the
//! platform's own surfaces are never refused for it.
//!
//! The share and the room are computed from the cores the program sees
//! (`std::thread::available_parallelism`, the same machine): on the
//! machine these tests were written on (12 cores) 8 engine threads, a room
//! of 776 and a share of 388.
//!
//! **How the test knows the share is full.** A request counts from the
//! moment it is to be given to the code, one waiting for its turn in the
//! engine process included (32 a thread run at once; the others of the
//! share wait in the process and show nothing). So the test does not count
//! what is in the code: it sends `share + K` requests at once (K = 16), each
//! holding its code [`HELD_MS`]; exactly K are refused at once and exactly
//! `share` are served `200` in the end, whatever the order of arrival. When
//! the K refusals are back the share is full, and it stays full until the
//! first held request ends, at the earliest [`HELD_MS`] after the first was
//! sent: what is asserted "while the share is full" is asserted inside that
//! time, and the test fails in its own words if it was too slow.
//!
//! **The times.** A request waiting its turn begins its code only when one
//! before it has ended, and its `request-time` (30 s by default) counts from
//! when it was given to the program. With 8 s held, the first 256 end at
//! about 8 s and the others at about 16 s: two turns well within 30 s.
//!
//! "As many requests at once to one Application as its engine process runs
//! at once (32 a thread) are all served, as before" is held by
//! `process_memory.rs`
//! (`what_an_engine_process_takes_at_once_each_doing_little_is_all_answered`:
//! 32 times the engine threads at once, each `200`), and not repeated here.
//!
//! The file need not run alone: a refusal inside a burst is only held to
//! come back before any held request could end, and the tight "at once" is
//! measured against a served request sent at the same moment, so a busy
//! machine slows both alike.
//!
//! Worst case while red: 2 × (388 + 16) requests held 8 s, each a timer in
//! one of two engine processes, plus one Job with at most three attempts,
//! under the rig's 4 GiB cap. One program at a time.

use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::body::memory_of;
use blackbox::memory_cap::locked;
use blackbox::people::{alice, installer};
use blackbox::records::event;
use blackbox::vm::{Vm, fixture_bundle};
use blackbox::{Response, wait};
use serde_json::{Value, json};

/// How long a held request's code waits: two turns of it within the
/// default `request-time` of 30 s.
const HELD_MS: u64 = 8_000;

/// How many requests past the share are sent with it.
const K: usize = 16;

/// The answer to a request that finds no room, exactly.
const BUSY: &str = "Busy: try again shortly.\n";

/// The program's room and one Application's share on this machine.
struct Room {
    room: usize,
    share: usize,
}

fn room_on_this_machine() -> Room {
    let cores = thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = cores.clamp(2, 8);
    let room = 97 * threads;
    Room {
        room,
        share: room / 2,
    }
}

/// The program with `count` Applications of `limits.js`, named
/// `requests-<n>`.
fn start(count: usize) -> (Vm, Vec<String>) {
    let vm = admin::start();
    let names: Vec<String> = (0..count).map(|n| format!("requests-{n}")).collect();
    for name in &names {
        vm.install(name, &fixture_bundle("limits.js"));
    }
    (vm, names)
}

/// `GET <path>` of `application` as alice, given a minute.
fn get(vm: &Vm, application: &str, path: &str) -> Response {
    vm.request(application, path)
        .as_user(&alice())
        .timeout(Duration::from_secs(60))
        .send()
}

/// One answer of the requests sent at once: the response and how long it
/// took from its own sending.
struct Answer {
    response: Response,
    took: Duration,
}

/// Requests sent at once: their answers as they come, and when the first
/// was sent.
struct Sent {
    answers: Receiver<Answer>,
    count: usize,
    began: Instant,
}

/// Sends `count` requests of `application` at once on threads of `scope`,
/// each holding its code [`HELD_MS`].
fn send_at_once<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    vm: &'scope Vm,
    application: &'scope str,
    count: usize,
) -> Sent {
    let (sender, answers) = sync_channel(count);
    let began = Instant::now();
    for n in 0..count {
        let sender = sender.clone();
        scope.spawn(move || {
            let sent = Instant::now();
            let response = get(vm, application, &format!("/wait?ms={HELD_MS}&say=held-{n}"));
            // The channel holds every answer: a send never waits. When the
            // receiver is gone the test has already failed, and that
            // failure is the one to read: nothing more is said here.
            sender
                .send(Answer {
                    response,
                    took: sent.elapsed(),
                })
                .unwrap_or_default();
        });
    }
    Sent {
        answers,
        count,
        began,
    }
}

/// The next `wanted` answers of `sent` that `pick` takes, within `within`;
/// the others received meanwhile are kept in `others`. Fails in the
/// harness's own words when they are not all back in time.
fn receive(
    sent: &Sent,
    wanted: usize,
    within: Duration,
    pick: impl Fn(&Answer) -> bool,
    others: &mut Vec<Answer>,
) -> Vec<Answer> {
    let deadline = Instant::now() + within;
    let mut picked = Vec::new();
    while picked.len() < wanted {
        let left = deadline.saturating_duration_since(Instant::now());
        match sent.answers.recv_timeout(left) {
            Ok(answer) if pick(&answer) => picked.push(answer),
            Ok(answer) => others.push(answer),
            Err(_) => panic!(
                "the harness's own check: {} of {wanted} answers back within {within:?}; the others: {:?}",
                picked.len(),
                others.iter().map(|a| a.response.status).collect::<Vec<_>>()
            ),
        }
    }
    picked
}

/// Fails unless every answer of `sent` not yet received (all but `taken`
/// and `already`) is back within `within`, and those and `already` are all
/// served `200`; returns the times of the `200`s.
fn assert_rest_served(
    sent: &Sent,
    already: Vec<Answer>,
    taken: usize,
    within: Duration,
    context: &str,
) -> Vec<Duration> {
    let mut all = already;
    let rest = sent.count - taken - all.len();
    let mut ignored = Vec::new();
    all.extend(receive(sent, rest, within, |_| true, &mut ignored));
    let not_served: Vec<String> = all
        .iter()
        .filter(|a| a.response.status != 200)
        .map(|a| a.response.describe())
        .collect();
    assert!(
        not_served.is_empty(),
        "{context}: of {} sent at once, exactly {taken} refused and the rest served; {} more were not served, the first: {:?}",
        sent.count,
        not_served.len(),
        not_served.first()
    );
    all.iter().map(|a| a.took).collect()
}

/// The `share-full` records of `application` with `what` `requests`.
fn share_full(vm: &Vm, application: &str) -> usize {
    vm.records()
        .iter()
        .filter(|r| {
            event(r) == "share-full" && r["application"] == application && r["what"] == "requests"
        })
        .count()
}

/// Fails unless `response` is the busy answer exactly.
fn assert_busy_answer(response: &Response, context: &str) {
    assert_eq!(response.status, 503, "{context}: {}", response.describe());
    assert_eq!(
        (
            response.header("retry-after"),
            response.header("content-type"),
            response.header("x-vm-limit"),
        ),
        (Some("1"), Some("text/plain; charset=utf-8"), None),
        "{context}: `retry-after: 1`, text, and no `x-vm-limit` (it reached no limit of its own): {}",
        response.describe()
    );
    assert_eq!(response.text(), BUSY, "{context}: {}", response.describe());
}

/// Fails unless a refusal sent inside a burst of requests at once came back
/// before any held request of the burst could have ended: it did not wait
/// for a place. Its time is the program's work on the whole burst (1.3 s
/// alone on 12 cores, past 2 s beside other test files), so no tighter
/// bound is taken here: that is [`assert_at_once`]'s, on a request sent
/// alone.
fn assert_back_within_the_burst(took: Duration, context: &str) {
    assert!(
        took < Duration::from_millis(HELD_MS / 2),
        "{context}: back before any held request could end (well under {HELD_MS} ms), it did not wait for a place; took {took:?}"
    );
}

/// Fails unless a refusal sent alone while the share is full, which took
/// `took`, was answered at once: of the order of a served request sent
/// alone at the same moment (`reference`), and far below [`HELD_MS`].
///
/// The bound is 3 × `reference` + 250 ms (chosen by the test agent): a
/// refusal does less than a served request (no code runs), so on a busy
/// machine it is slowed as much as the reference is, which the factor and
/// the 250 ms of a scheduler's turns absorb; a refusal that waited for a
/// place would wait for a held request to end, seconds, far past it. It is
/// also held below a quarter of [`HELD_MS`] whatever the reference is.
fn assert_at_once(took: Duration, reference: Duration, context: &str) {
    let bound =
        (reference * 3 + Duration::from_millis(250)).min(Duration::from_millis(HELD_MS / 4));
    assert!(
        took <= bound,
        "{context}: answered at once, never waited for: took {took:?}, a served request sent alone at the same moment took {reference:?}, the bound is {bound:?}"
    );
}

/// Fails unless the request `response` answers ran no code, has one
/// `request` record with status 503 and no log entry of `application`.
fn assert_busy_records(vm: &Vm, application: &str, response: &Response, context: &str) {
    assert_busy_request(vm, application, &response.request_id(), context);
}

fn assert_busy_request(vm: &Vm, application: &str, id: &str, context: &str) {
    let records = vm.records_of_id(id);
    records.assert_no_application_code_ran();
    let request: Vec<&serde_json::Value> = records.of_event("request");
    assert!(
        request.len() == 1 && request[0]["status"] == 503,
        "{context}: one `request` record with status 503, got {request:?}"
    );
    let page = blackbox::logs::page(&vm.api_as(&installer()), application, "?limit=1000");
    assert!(
        !page.requests().iter().any(|r| r.as_deref() == Some(id)),
        "{context}: expected no log entry of the refused request {id} of {application}"
    );
}

/// `GET` of `application` that would end at once, timed.
fn one_more(vm: &Vm, application: &str) -> (Response, Duration) {
    let began = Instant::now();
    let response = get(vm, application, "/wait?ms=1");
    (response, began.elapsed())
}

/// Fails in the harness's own words if the share may no longer be full:
/// the first held request may end [`HELD_MS`] after `began`.
fn assert_still_full(began: Instant, context: &str) {
    let elapsed = began.elapsed();
    assert!(
        elapsed < Duration::from_millis(HELD_MS),
        "the harness's own check: {context} was asserted {elapsed:?} after the first held request was sent, past the {HELD_MS} ms after which the share may no longer be full: the test was too slow on this machine"
    );
}

#[test]
fn an_application_at_its_share_of_requests_is_answered_busy_while_another_is_served() {
    let _lock = locked();
    let Room { share, .. } = room_on_this_machine();
    let (vm, names) = start(2);
    let (a, b) = (names[0].as_str(), names[1].as_str());
    let memory_before = memory_of(vm.pid(), "VmRSS");
    let (refused, served) = thread::scope(|scope| {
        let sent = send_at_once(scope, &vm, a, share + K);
        let mut early_served = Vec::new();
        let refused = receive(
            &sent,
            K,
            Duration::from_millis(HELD_MS),
            |x| x.response.status == 503,
            &mut early_served,
        );
        println!(
            "share {share}, K {K}: the {K} refusals back {:?} after the first was sent",
            sent.began.elapsed()
        );
        // The share is full: until the first held request ends.
        let (next, next_took) = one_more(&vm, a);
        assert_busy_answer(&next, "A's next while its share is full");
        let (other, other_took) = one_more(&vm, b);
        assert_eq!(other.status, 200, "B: {}", other.describe());
        println!("A's next refused in {next_took:?}; B's served in {other_took:?}");
        // B at once: it waited for no held request of A to end.
        assert!(
            other_took < Duration::from_millis(HELD_MS / 4),
            "B served at once, took {other_took:?}"
        );
        assert_at_once(next_took, other_took, "A's next while its share is full");
        let api = vm.api_as(&installer()).get("/v1/applications");
        assert_eq!(api.status, 200, "the API: {}", api.describe());
        assert_still_full(sent.began, "A's next refused, B and the API served");
        println!(
            "the program's resident memory: {} MiB before, {} MiB with the share full",
            memory_before / 1024 / 1024,
            memory_of(vm.pid(), "VmRSS") / 1024 / 1024
        );
        let served =
            assert_rest_served(&sent, early_served, K, Duration::from_secs(40), "A's held");
        (refused, served)
    });
    println!(
        "A's {} held requests served after {:?} to {:?}",
        served.len(),
        served.iter().min(),
        served.iter().max()
    );
    assert_eq!(refused.len(), K);
    println!(
        "the {K} refusals of the burst took at most {:?}",
        refused.iter().map(|a| a.took).max()
    );
    for (n, answer) in refused.iter().enumerate() {
        let context = format!("A's refusal {n}");
        assert_busy_answer(&answer.response, &context);
        assert_back_within_the_burst(answer.took, &context);
        assert_busy_records(&vm, a, &answer.response, &context);
    }
    assert_eq!(
        share_full(&vm, a),
        1,
        "one `share-full` `requests` for A, none again within the minute"
    );
    let (after, _) = one_more(&vm, a);
    assert_eq!(
        after.status,
        200,
        "A's next once its requests ended: {}",
        after.describe()
    );
}

/// The third Application has room in its own share. Its Job competes
/// with HTTP requests for the same installation-wide places.
fn pause_busy_job(vm: &Vm, name: &str) -> Value {
    let api = vm.api_as(&alice());
    let path = format!("/v1/applications/{name}/jobs");
    let job = api
        .post(&path, &json!({"name":"digest"}))
        .expect_status(201)
        .json();
    let queued = wait::until(
        "failed Job pending retry",
        Duration::from_millis(HELD_MS),
        Duration::from_millis(40),
        || {
            let work = api.get(&path).expect_status(200).json();
            let current = &work["jobs"][0];
            (current["last_run"]["state"] == "failed" && current["state"] == "queued")
                .then(|| current.clone())
        },
    );
    assert_eq!(queued["id"], job["id"]);
    assert!(queued["next_at"].is_string());
    let paused = api
        .post(
            &format!("{path}/{}", job["id"].as_str().unwrap()),
            &json!({"action":"pause"}),
        )
        .expect_status(200)
        .json();
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["last_run"], queued["last_run"]);
    assert_eq!(paused["last_run"]["attempt"], 1);
    paused
}

fn assert_retry_when_room_returns(vm: &Vm, name: &str, paused: &Value) {
    let api = vm.api_as(&alice());
    let path = format!("/v1/applications/{name}/jobs");
    api.post(
        &format!("{path}/{}", paused["id"].as_str().unwrap()),
        &json!({"action":"resume"}),
    )
    .expect_status(200);
    let retried = wait::until(
        "successful retry with room",
        Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let work = api.get(&path).expect_status(200).json();
            let current = &work["jobs"][0];
            (current["state"] == "succeeded").then(|| current["last_run"].clone())
        },
    );
    let busy = &paused["last_run"];
    assert_eq!(retried["attempt"], 2);
    assert_eq!(retried["id"], busy["id"]);
    assert_ne!(retried["request"], busy["request"]);
    blackbox::logs::wait_for_entry(
        &vm.api_as(&installer()),
        name,
        retried["request"].as_str().unwrap(),
    );
    let id = busy["request"].as_str().unwrap();
    assert_busy_request(vm, name, id, "Job without a place");
    let request = vm.records_of_id(id).request;
    assert_eq!(request["application"], name);
    assert_eq!(request["method"], "POST");
    assert_eq!(request["path"], "/");
    assert!(request.get("limit").is_none());
    // Only the HTTP request after the burst and the retry reached code.
    admin::wait_for_usage(vm, name, 2, 1);
}

#[test]
fn two_applications_at_their_share_fill_the_program_and_a_third_is_answered_busy() {
    let _lock = locked();
    let Room { room, share } = room_on_this_machine();
    assert_eq!(2 * share, room, "the harness's own arithmetic");
    let (vm, names) = start(3);
    let (a, b, third) = (names[0].as_str(), names[1].as_str(), names[2].as_str());
    let mut bundle = fixture_bundle("limits.js");
    bundle.push_str("\nglobalThis.default.job = async () => { console.log('job ran'); };");
    let mut version = blackbox::api::version_body(&bundle);
    version["declared_access"]["jobs"] = json!(["digest"]);
    vm.api_as(&installer())
        .send_version_verified(third, &version)
        .expect_status(201);
    let paused = thread::scope(|scope| {
        // A exactly at its share, refused nothing; then B past its own.
        let sent_a = send_at_once(scope, &vm, a, share);
        blackbox::wait::rounds(1, Duration::from_millis(1000), |_| {});
        let sent_b = send_at_once(scope, &vm, b, share + K);
        let mut early_b = Vec::new();
        let refused_b = receive(
            &sent_b,
            K,
            Duration::from_millis(HELD_MS),
            |x| x.response.status == 503,
            &mut early_b,
        );
        println!(
            "share {share}, K {K}: B's {K} refusals back {:?} after A's first was sent",
            sent_a.began.elapsed()
        );
        // The program is full: until A's first held request ends.
        let (refused, took) = one_more(&vm, third);
        assert_busy_answer(&refused, "the third Application's request");
        let (refused_a, took_a) = one_more(&vm, a);
        assert_busy_answer(&refused_a, "A's next, at its share with the program full");
        // The reference: the API, served, sent alone at the same moment.
        let api_began = Instant::now();
        let api = vm.api_as(&installer()).get("/v1/applications");
        let api_took = api_began.elapsed();
        assert_eq!(api.status, 200, "the API: {}", api.describe());
        println!(
            "the third refused in {took:?}, A's next in {took_a:?}; the API served in {api_took:?}"
        );
        assert_at_once(took, api_took, "the third Application's request");
        assert_at_once(
            took_a,
            api_took,
            "A's next, at its share with the program full",
        );
        assert_still_full(sent_a.began, "the third's and A's refusals");
        assert_eq!(
            share_full(&vm, third),
            0,
            "no `share-full` for an Application within its share refused for the program's room"
        );
        assert_eq!(
            share_full(&vm, a),
            1,
            "A at its share with the program full: the refusal is the share's, with its record"
        );
        assert_eq!(share_full(&vm, b), 1, "one `share-full` for B");
        assert_busy_records(&vm, third, &refused, "the third's refusal");
        println!(
            "B's {K} refusals of the burst took at most {:?}",
            refused_b.iter().map(|a| a.took).max()
        );
        for answer in &refused_b {
            assert_busy_answer(&answer.response, "B's refusal");
            assert_back_within_the_burst(answer.took, "B's refusal");
        }
        let paused = pause_busy_job(&vm, third);
        assert_still_full(sent_a.began, "the third Application's Job");
        let served_a =
            assert_rest_served(&sent_a, Vec::new(), 0, Duration::from_secs(40), "A's held");
        let served_b = assert_rest_served(&sent_b, early_b, K, Duration::from_secs(40), "B's held");
        println!(
            "A's held served after {:?} to {:?}, B's after {:?} to {:?}",
            served_a.iter().min(),
            served_a.iter().max(),
            served_b.iter().min(),
            served_b.iter().max()
        );
        paused
    });
    let (after, _) = one_more(&vm, third);
    assert_eq!(after.status, 200, "the third's next: {}", after.describe());
    assert_retry_when_room_returns(&vm, third, &paused);
}
