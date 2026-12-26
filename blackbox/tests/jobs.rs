//! Scheduled and background work. Observe dispatch through the Application's
//! writes, independently of the scheduler's account of what it did.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use blackbox::api::{assert_recent_rfc3339, parse_rfc3339};
use blackbox::deploy::{commit_all, deploy_ok, deploy_project, hand_written, own, signed_in};
use blackbox::history::history_where;
use blackbox::local::{Local, OUTSIDER, Requested, local_project};
use blackbox::logs::logs;
use blackbox::oidc::{Outage, Provider};
use blackbox::own_database::OwnDatabase;
use blackbox::people::{administrator, alice, bob, dana, installer};
use blackbox::project::{checked_project, manifest_ts, pulled_by_hand};
use blackbox::records::user_of;
use blackbox::resources::revoke;
use blackbox::scenario::{self, READERS, RESOURCE, Scenario};
use blackbox::sdk::{self, Built, SDK_REQUEST_TIMEOUT, TempProject, version_body_of};
use blackbox::sealed::{Dump, Markers};
use blackbox::sessions::{
    ADA, GRACE, Installation, ada, administered, oidc_options, post_as_tool, wait_past,
};
use blackbox::sharing::{add, everyone, group, remove};
use blackbox::sql::Sql;
use blackbox::tool::{Machine, bearer, signed_in_as};
use blackbox::tool_sign_ins::{Challenge, Decision};
use blackbox::{Api, Response, User, Vm, admin, assert_api_error, limits, wait};
use serde_json::{Value, json};

const APP: &str = "dispatch";
const JOBS: &str = "/v1/applications/dispatch/jobs";
const MANIFEST: &str = include_str!("../fixtures/jobs/manifest.ts");
const MIGRATION: &str = include_str!("../fixtures/jobs/attempts.sql");
const PRIVATE: &str = "job-payload-private-marker";
const POLL: Duration = Duration::from_millis(80);
const WITHIN: Duration = Duration::from_secs(25);

fn project_files(project: &TempProject) {
    project
        .write("manifest.ts", MANIFEST)
        .write("src/index.ts", include_str!("../fixtures/jobs/index.ts"));
}

fn fixture() -> &'static Built {
    static BUILT: OnceLock<Result<Built, String>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let project = checked_project("dispatch");
            project_files(&project);
            project.write("migrations/0000_attempts.sql", MIGRATION);
            sdk::build(&project.dir)
        })
        .as_ref()
        .unwrap()
}

fn installed() -> (Vm, OwnDatabase) {
    let vm = scenario::vm();
    let db = sdk::install(&vm, fixture());
    (vm, db)
}

fn observe(db: &OwnDatabase) -> Vec<Value> {
    db.column(
        "SELECT (observation::jsonb || jsonb_build_object(
            'identity', attached::jsonb, 'start', extract(epoch from started),
            'end', extract(epoch from finished)))::text FROM attempts ORDER BY seq",
    )
    .iter()
    .map(|row| serde_json::from_str(row).unwrap())
    .collect()
}

fn attempts(db: &OwnDatabase, count: usize) -> Vec<Value> {
    let rows = wait::poll_until(WITHIN, POLL, || observe(db), |rows| rows.len() >= count);
    assert_eq!(rows.len(), count, "dispatches: {rows:?}");
    rows
}

fn id(job: &Value) -> &str {
    job["id"].as_str().filter(|s| !s.is_empty()).unwrap()
}

fn private(text: &str) {
    for marker in [PRIVATE, "internal-failure-marker"] {
        assert!(!text.contains(marker), "exposed {marker}");
    }
}

fn list(answer: &Response) -> Vec<Value> {
    private(&answer.text());
    let jobs = answer.expect_status(200).json();
    jobs["jobs"].as_array().unwrap().clone()
}

fn jobs(api: &Api<'_>) -> Vec<Value> {
    list(&api.get(JOBS))
}

fn find(all: Vec<Value>, job: &str) -> Value {
    all.into_iter().find(|j| id(j) == job).expect("job listed")
}

fn await_state(job: &str, state: &str, mut read: impl FnMut() -> Vec<Value>) -> Value {
    let seen = wait::poll_until(WITHIN, POLL, || find(read(), job), |j| j["state"] == state);
    assert_eq!(seen["state"], state, "job: {seen}");
    if matches!(state, "failed" | "blocked") {
        assert!(seen["reason"].as_str().is_some_and(|s| !s.is_empty()));
    } else {
        assert_eq!(seen.get("reason"), Some(&Value::Null));
    }
    seen
}

fn state(api: &Api<'_>, job: &str, wanted: &str) -> Value {
    await_state(job, wanted, || jobs(api))
}

fn submit(api: &Api<'_>, body: &Value) -> Value {
    let response = api.post(JOBS, body);
    private(&response.text());
    let job = response.expect_status(201).json();
    assert_eq!(job["name"], body["name"]);
    assert_eq!(job.get("every_seconds"), Some(&body["every_seconds"]));
    assert!(job.get("payload_json").is_none() && job.get("payload").is_none());
    job
}

fn change(api: &Api<'_>, job: &str, action: &str, expected: &str) -> Value {
    let updated = api
        .post(&format!("{JOBS}/{job}"), &json!({"action":action}))
        .expect_status(200)
        .json();
    assert_eq!(id(&updated), job);
    assert_eq!(updated["state"], expected);
    private(&updated.to_string());
    updated
}

fn enqueue(vm: &Vm, user: &User, payload: &Value) -> Response {
    vm.request(APP, "/enqueue")
        .as_user(user)
        .method("POST")
        .json(payload)
        .timeout(SDK_REQUEST_TIMEOUT)
        .send()
}

fn assert_identity(row: &Value, user: &str) {
    assert_eq!(row["calls"], 1, "reused Application code");
    assert_eq!(row["user"], user, "SDK identity");
    assert_eq!(row["identity"]["user_id"], user, "vm.identity()");
    assert_eq!(row["identity"]["application"], APP);
    assert_eq!(row["identity"]["actor"], "user");
    assert!(row["identity"]["request"].is_string());
    assert_recent_rfc3339(&row["scheduledAt"], 90, "job event");
}

#[test]
fn the_manifest_and_server_check_the_names_independently() {
    let project = checked_project("job-names");
    let vm = scenario::vm();
    let owner = vm.api_as(&installer());
    owner.create_application(APP).expect_status(201);
    let mut version = owner.verified_version_body(
        APP,
        &blackbox::api::version_body(&blackbox::fixture_bundle("honest.js")),
    );
    let names = |count| json!((0..count).map(|n| format!("job_{n}")).collect::<Vec<_>>());
    let manifest = |jobs: &str| {
        project
            .write(
                "manifest.ts",
                &manifest_ts(APP, "{}")
                    .replace("resources: {},", &format!("resources: {{}}, jobs: {jobs},")),
            )
            .manifest()
    };
    for invalid in [
        Value::Null,
        json!(["sync", "sync"]),
        json!(["Bad"]),
        json!(["other/path"]),
        json!(["a".repeat(64)]),
        json!([false]),
        json!("sync"),
        names(33),
    ] {
        version["declared_access"]["jobs"] = invalid.clone();
        owner.send_version_raw(APP, &version).expect_status(400);
        assert_eq!(manifest(&invalid.to_string()).code, Some(2), "{invalid}");
    }
    assert_eq!(manifest("Array.of('work')").code, Some(2));
    let valid = names(32);
    let run = manifest(&valid.to_string());
    assert_eq!(run.code, Some(0), "{}", run.describe());
    assert_eq!(run.json().unwrap()["declared_access"]["jobs"], valid);
    let mut version = version_body_of(fixture());
    version["declared_access"]["jobs"] = valid;
    owner
        .send_version_verified(APP, &version)
        .expect_status(201);
}

#[test]
fn the_api_lists_no_work_for_an_older_application_and_refuses_undeclared_jobs() {
    let vm = Vm::with_stand_in(&[(APP, "honest.js")]);
    let api = vm.api_as(&alice());
    vm.api_request(JOBS).send().expect_status(401);
    assert!(jobs(&api).is_empty());
    let refused = api.post(JOBS, &json!({"name":"digest"}));
    assert!((400..500).contains(&refused.status));
    assert!(jobs(&api).is_empty());
}

#[test]
fn jobs_list_requires_sign_in_and_works_before_a_first_schedule() {
    let vm = Vm::with_stand_in(&[(APP, "honest.js")]);
    let machine = Machine::new();
    let list = ["jobs", "list", APP, "--json"];
    machine.run(&list).json_error(4, "not-signed-in");
    machine.sign_in(&vm, &alice());
    assert_eq!(machine.run(&list).ok_json(), json!({"jobs":[]}));
}

#[test]
fn typed_deploy_and_the_signed_in_tools_management_commands() {
    let vm = scenario::vm();
    let builder = signed_in(&vm);
    let project = deploy_project("deploy-jobs", APP);
    project_files(&project);
    hand_written(&builder, &project, "attempts", MIGRATION);
    commit_all(&project.dir, "Record scheduled attempts");
    deploy_ok(&builder, &project.dir);
    let owner = vm.api_as(&dana());
    let version = owner.get_version(APP, 1).expect_status(200).json();
    assert_eq!(
        version["declared_access"]["jobs"],
        fixture().declared_access["jobs"]
    );
    owner.share_with_everyone(APP);

    let machine = signed_in_as(&vm, &bob());
    for invalid in ["0", "-1", "31536001", "1.5"] {
        let run = machine.run(&[
            "jobs", "schedule", APP, "digest", "--every", invalid, "--json",
        ]);
        assert!(run.code.is_some_and(|c| c != 0), "{}", run.describe());
    }
    let payload = json!({"key":"cli","private":PRIVATE}).to_string();
    let schedule = machine
        .run(&[
            "jobs",
            "schedule",
            APP,
            "digest",
            "--every",
            "31536000",
            "--payload",
            &payload,
            "--json",
        ])
        .ok_json();
    private(&schedule.to_string());
    assert_eq!(schedule["user"], bob().id);
    assert_eq!(schedule["every_seconds"], 31536000);
    assert_eq!(schedule.get("last_run"), Some(&Value::Null));
    assert!(schedule["next_at"].is_string());
    let job = id(&schedule);
    for (action, status) in [
        ("pause", "paused"),
        ("resume", "queued"),
        ("cancel", "cancelled"),
    ] {
        let after = machine.run(&["jobs", action, APP, job, "--json"]).ok_json();
        assert_eq!(id(&after), job);
        assert_eq!(after["state"], status);
        assert_eq!(find(jobs(&vm.api_as(&bob())), job), after);
        private(&after.to_string());
        if action == "pause" {
            let text = machine.run(&["jobs", "list", APP]).ok_text();
            assert!(text.contains(job) && text.contains("paused"));
            private(&text);
        }
    }
    let once = machine
        .run(&[
            "jobs",
            "run",
            APP,
            "digest",
            "--payload",
            &payload,
            "--json",
        ])
        .ok_json();
    private(&once.to_string());
    state(&vm.api_as(&bob()), id(&once), "succeeded");
    let all = machine.run(&["jobs", "list", APP, "--json"]).ok_json();
    private(&all.to_string());
    assert_eq!(all["jobs"][0]["id"], once["id"]);
    assert_eq!(all["jobs"][0].get("every_seconds"), Some(&Value::Null));
    assert_eq!(all["jobs"][1]["id"], schedule["id"]);
    assert_eq!(observe(&own(&vm, APP))[0]["key"], "cli");
    assert!(jobs(&owner).is_empty());
}

#[test]
fn management_uses_the_exact_spelling_of_the_job_id() {
    let (vm, _) = installed();
    let api = vm.api_as(&alice());
    let schedule = submit(&api, &json!({"name":"digest","every_seconds":3600}));
    let sql = admin::platform_sql(&vm);
    let original = id(&schedule);
    assert_eq!(
        sql.value("SELECT id::uuid::text FROM jobs").as_deref(),
        Some(original)
    );
    let compact = original.replace('-', "");
    let pause = json!({"action":"pause"});
    for unknown in ["bad-id", &compact, "d23f6baf-a393-4400-98df-3f4a99a1865f"] {
        assert_api_error(
            &api.post(&format!("{JOBS}/{unknown}"), &pause),
            404,
            "not-found",
        );
    }
    change(&api, original, "pause", "paused");
    assert_eq!(
        sql.batch("UPDATE jobs SET id=replace(id,'-','') RETURNING 1")
            .len(),
        1
    );
    assert_eq!(id(&jobs(&api)[0]), compact);
    let cancel = json!({"action":"cancel"});
    assert_api_error(
        &api.post(&format!("{JOBS}/{original}"), &cancel),
        404,
        "not-found",
    );
    change(&api, &compact, "cancel", "cancelled");
}

#[test]
fn no_anonymous_or_caller_selected_authority_and_only_the_owner_controls_work() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let body = json!({"name":"digest","every_seconds":31536000});
    vm.api_request(JOBS).send().expect_status(401);
    vm.api_request(JOBS)
        .method("POST")
        .json(&body)
        .send()
        .expect_status(401);
    for (field, value) in [
        ("name", json!("Bad")),
        ("user", json!("bob")),
        ("groups", json!(["admins"])),
        ("credential", json!("fake")),
        ("application", json!("other")),
        ("url", json!("https://example.invalid")),
        ("every_seconds", Value::Null),
        ("every_seconds", json!(-1)),
        ("every_seconds", json!(0)),
        ("every_seconds", json!(1.5)),
        ("every_seconds", json!(31536001)),
        ("payload_json", json!("not JSON")),
        ("payload_json", json!({"user":"bob"})),
    ] {
        let mut bad = body.clone();
        bad[field] = value;
        assert_api_error(&api.post(JOBS, &bad), 400, "malformed");
    }
    assert!((400..500).contains(&api.post(JOBS, &json!({"name":"missing"})).status));
    assert!(jobs(&api).is_empty());
    let schedule = submit(&api, &body);
    let path = format!("{JOBS}/{}", id(&schedule));
    let pause = json!({"action":"pause"});
    vm.api_request(&path)
        .method("POST")
        .json(&pause)
        .send()
        .expect_status(401);
    for other in [bob(), installer(), administrator()] {
        let stranger = vm.api_as(&other);
        assert!(jobs(&stranger).is_empty());
        for action in ["pause", "resume", "cancel"] {
            assert_api_error(
                &stranger.post(&path, &json!({"action":action})),
                404,
                "not-found",
            );
        }
    }
    let owner = vm.api_as(&installer());
    owner.create_application("other").expect_status(201);
    owner.share_with_everyone("other");
    owner
        .send_version_verified("other", &version_body_of(fixture()))
        .expect_status(201);
    let elsewhere = format!("/v1/applications/other/jobs/{}", id(&schedule));
    assert_api_error(&api.post(&elsewhere, &pause), 404, "not-found");
    for bad in [
        json!({"action":"resume","user":"bob"}),
        json!({"action":"run"}),
    ] {
        assert_api_error(&api.post(&path, &bad), 400, "malformed");
    }
    assert_eq!(jobs(&api), std::slice::from_ref(&schedule));

    let fake = json!({"id":"forged","name":"digest","attempt":1,"payload":{"user":"bob"}});
    let response = vm
        .request(APP, "/_vm/job")
        .as_user(&alice())
        .method("POST")
        .header("x-vm-job", "digest")
        .json(&fake)
        .send();
    if response.status == 200 {
        assert_eq!(response.json()["route"], "fetch");
    }
    // Match the method and path shown in the request record, even naming
    // real work. The HTTP handler must still see an ordinary request.
    let ordinary = vm
        .request(APP, "/")
        .as_user(&alice())
        .method("POST")
        .header("x-vm-job", id(&schedule))
        .header("x-vm-job-attempt", "1")
        .json(&fake)
        .send();
    assert_eq!(ordinary.expect_status(200).json()["route"], "fetch");
    assert_eq!(jobs(&api), [schedule]);
    assert!(observe(&db).is_empty(), "HTTP dispatched a job directly");
}

#[test]
fn enqueue_returns_before_completion_and_each_users_effects_agree_across_both_logs() {
    let (vm, db) = installed();
    let alice = alice().in_groups(&["staff"]);
    let api = vm.api_as(&alice);
    let slow = vm
        .request(APP, "/slow")
        .as_user(&bob())
        .timeout(SDK_REQUEST_TIMEOUT)
        .send()
        .expect_status(200)
        .json();
    assert!(
        observe(&db).iter().all(|row| row["end"].is_null()),
        "request waited for the work to finish"
    );
    let payload = json!({"key":"audio-12","user":"bob","groups":["admins"],"private":PRIVATE});
    let answer = enqueue(&vm, &alice, &payload);
    let accepted = answer.expect_status(200).json();
    let job = state(&api, id(&accepted), "succeeded");
    assert_eq!(job["name"], "transcribe");
    assert_eq!(job["user"], alice.id);
    assert_eq!(job.get("next_at"), Some(&Value::Null));
    assert_ne!(job["last_run"]["request"], answer.request_id());
    let other = state(&vm.api_as(&bob()), id(&slow), "succeeded");
    assert_eq!(jobs(&api), std::slice::from_ref(&job));
    assert_eq!(jobs(&vm.api_as(&bob())), std::slice::from_ref(&other));
    let rows = observe(&db);
    assert_eq!(rows.len(), 2);
    let changes = history_where(&db, "h.table_name='attempts' AND h.kind='insert'");
    assert_eq!(changes.len(), 2);
    let log = vm.api_as(&administrator()).operation_log_entries();
    for (work, who) in [(&job, &alice), (&other, &bob())] {
        let run = &work["last_run"];
        let row = rows.iter().find(|r| r["id"] == run["id"]).unwrap();
        assert_identity(row, &who.id);
        assert_eq!(row["groups"], json!(who.groups));
        assert_eq!(row["name"], work["name"]);
        assert_eq!(row["attempt"], 1);
        assert_eq!(run["attempt"], 1);
        assert_eq!(run["request"], row["identity"]["request"]);
        if work == &job {
            assert_eq!(row["key"], "audio-12");
        } else {
            assert_eq!(row["size"], 4, "omitted payload is null");
        }
        assert_insert_attribution(&changes, &log, &run["request"], &who.id);
    }
    assert_ne!(id(&job["last_run"]), id(&other["last_run"]));
    private(&json!(log).to_string());
    private(&json!(changes).to_string());
}

fn assert_insert_attribution(changes: &[Value], log: &[Value], request: &Value, user: &str) {
    let change = changes.iter().find(|c| c["request"] == *request).unwrap();
    assert_eq!(change["application"], APP);
    assert_eq!(change["user_id"], user);
    assert_eq!(change["actor"], "user");
    assert!(log.iter().any(|entry| entry["request"] == *request
        && entry["user"] == user
        && entry["application"] == APP
        && entry["version"] == 1
        && entry["actor"] == "user"
        && entry["own_database"] == true
        && entry["operation"] == "execute"
        && entry["outcome"] == "allowed"));
}

fn assert_job_request(vm: &Vm, request: &Value, user: &str, status: u16) -> Value {
    let records = vm.records_of_id(request.as_str().unwrap());
    assert_eq!(records.of_event("request").len(), 1);
    let record = &records.request;
    assert_eq!(record["application"], APP);
    assert_eq!(user_of(record), Some(user));
    assert_eq!(record["method"], "POST");
    assert_eq!(record["path"], "/");
    assert_eq!(record["status"], status);
    assert_eq!(record["version"], 1);
    private(&record.to_string());
    records.request
}

#[test]
fn only_dispatched_attempts_count_and_each_carries_its_own_request_through_both_logs() {
    let (vm, db) = installed();
    // Arrange a refusal before either counted request, so waiting for
    // both to appear in Usage also covers a flush after the refusal.
    let owner = vm.api_as(&installer());
    let denied = vm.api_as(&bob());
    let schedule = submit(&denied, &json!({"name":"digest", "every_seconds":3600}));
    owner
        .change_sharing(APP, &remove(&[everyone()]))
        .expect_status(200);
    admin::platform_sql(&vm).batch("UPDATE jobs SET next_at=now()");
    let blocked = state(&denied, id(&schedule), "blocked");
    assert!(blocked["last_run"].is_null());
    let refused = vm.wait_for_record("refused Job request", |r| {
        r["event"] == "request"
            && r["method"] == "POST"
            && r["path"] == "/"
            && r["application"] == APP
    });
    assert_eq!(refused["status"], 403);
    assert_eq!(user_of(&refused), Some(bob().id.as_str()));
    assert!(refused["version"].is_null());
    vm.records_of_id(refused["request"].as_str().unwrap())
        .assert_no_application_code_ran();
    owner.share_with_everyone(APP);
    let api = vm.api_as(&alice());
    let job = submit(
        &api,
        &json!({"name":"retry", "payload_json":json!({"private":PRIVATE}).to_string()}),
    );
    let done = state(&api, id(&job), "succeeded");
    let rows = observe(&db);
    assert_eq!(rows.len(), 2);
    assert_eq!(done["last_run"]["request"], rows[1]["identity"]["request"]);
    assert_ne!(
        rows[0]["identity"]["request"],
        rows[1]["identity"]["request"]
    );
    let changes = history_where(&db, "h.table_name='attempts' AND h.kind='insert'");
    assert_eq!(changes.len(), 2);
    let log = vm.api_as(&administrator()).operation_log_entries();
    assert!(
        !log.iter()
            .any(|entry| entry["request"] == refused["request"])
    );
    for (i, status) in [500, 204].into_iter().enumerate() {
        let row = &rows[i];
        assert_identity(row, &alice().id);
        assert_eq!(row["attempt"], i + 1);
        assert_eq!(row["id"], done["last_run"]["id"]);
        let request = &row["identity"]["request"];
        assert_ne!(request, &refused["request"]);
        assert_job_request(&vm, request, &alice().id, status);
        assert_insert_attribution(&changes, &log, request, &alice().id);
    }
    private(&json!(log).to_string());
    private(&json!(changes).to_string());
    for line in vm.lines() {
        private(&line.raw);
    }
    admin::wait_for_usage(&vm, APP, 2, 1);
    // The two attempts can straddle a UTC day boundary.
    let usage = admin::usage_rows(&vm, APP);
    assert!(usage.iter().all(|(_, user, _)| *user == alice().id));
    assert_eq!(usage.iter().map(|(_, _, n)| n).sum::<u64>(), 2);
}

#[test]
fn enqueue_requires_a_request_a_current_declaration_and_room_for_the_payload() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let denied = vm
        .request(APP, "/enqueue")
        .header("accept", "application/json")
        .send();
    assert_ne!(denied.status, 200);
    vm.request(APP, "/undeclared")
        .as_user(&alice())
        .send()
        .expect_status(403);
    let too_big = json!("a".repeat(16383)); // 16 KiB plus one, counting quotes.
    assert_api_error(
        &api.post(
            JOBS,
            &json!({"name":"digest","payload_json":too_big.to_string()}),
        ),
        400,
        "malformed",
    );
    enqueue(&vm, &alice(), &too_big).expect_status(403);
    assert!(jobs(&api).is_empty());

    let full = json!("a".repeat(16382));
    let once = enqueue(&vm, &alice(), &full).expect_status(200).json();
    state(&api, id(&once), "succeeded");
    assert_eq!(observe(&db)[0]["size"], 16384);
    let recursive = submit(&api, &json!({"name":"recurse"}));
    state(&api, id(&recursive), "succeeded");
    assert_eq!(jobs(&api).len(), 2);
    assert_eq!(observe(&db).len(), 2);

    // Same compiled code, different server-side declaration: the SDK
    // believes transcribe is allowed. Only a host check can stop it.
    let mut v = version_body_of(fixture());
    v["declared_access"]["jobs"] = json!(["digest"]);
    vm.api_as(&installer())
        .send_version_verified(APP, &v)
        .expect_status(201);
    enqueue(&vm, &alice(), &Value::Null).expect_status(403);
    assert_eq!(jobs(&api).len(), 2);
}

#[test]
fn a_load_has_no_foreground_authority_even_for_a_declared_job() {
    let (vm, db) = installed();
    let mut version = version_body_of(fixture());
    version["bundle"] = json!(blackbox::fixture_bundle("calls-at-load.js").replace(
        r#"invoke("whoami", {})"#,
        r#"invoke("enqueue", {name: "digest", payload: null})"#,
    ));
    vm.api_as(&installer())
        .send_version_verified(APP, &version)
        .expect_status(201);
    let answer = vm.get_as(&alice(), APP, "/").expect_status(200).json();
    blackbox::expect::assert_refused(
        &answer["atLoad"]["answered"],
        "no-request",
        "enqueue during load",
    );
    assert!(
        admin::platform_sql(&vm)
            .value("SELECT 1 FROM jobs")
            .is_none()
    );
    assert!(observe(&db).is_empty());
}

#[test]
fn a_local_request_explains_why_it_cannot_enqueue_on_the_signed_in_installation() {
    let (vm, db) = installed();
    let local = Local::new();
    local.machine.sign_in(&vm, &installer());
    let project = local_project(&local.machine, APP, &[]);
    project_files(&project);
    let run = local.request(&project.dir, "/enqueue", OUTSIDER, &[]);
    let response = Requested::of(&run);
    assert_eq!(response.status(), 403);
    assert!(
        response.text().to_lowercase().contains("local"),
        "{}",
        response.text()
    );
    assert!(jobs(&vm.api_as(&installer())).is_empty());
    assert!(observe(&db).is_empty());
}

#[test]
fn retry_after_restart_keeps_the_occurrence_and_user_but_gets_a_fresh_request_and_version() {
    let (vm, db) = installed();
    let user = alice().in_groups(&[READERS]);
    let job = submit(
        &vm.api_as(&user),
        &json!({"name":"fail","payload_json":json!({"private":PRIVATE}).to_string()}),
    );
    // The five-second backoff leaves time to restart with no dispatch in flight.
    let before = attempts(&db, 2);
    let pending = state(&vm.api_as(&user), id(&job), "queued");
    assert_eq!(pending["last_run"]["id"], before[0]["id"]);
    assert_eq!(pending["last_run"]["attempt"], 2);
    vm.api_as(&installer())
        .send_version_verified(APP, &version_body_of(fixture()))
        .expect_status(201);
    let vm = vm.restart();
    let api = vm.api_as(&user);
    let failed = state(&api, id(&job), "failed");
    assert_eq!(failed["last_run"]["attempt"], 3);
    assert_eq!(failed["last_run"]["state"], "failed");
    assert_eq!(failed.get("next_at"), Some(&Value::Null));
    let rows = observe(&db);
    assert_eq!(rows.len(), 3);
    let log = vm.api_as(&administrator()).operation_log_entries();
    let mut requests = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        assert_identity(row, &user.id);
        assert_eq!(row["groups"], json!([READERS]));
        assert_eq!(row["id"], failed["last_run"]["id"]);
        assert_eq!(row["attempt"], index + 1);
        assert_eq!(row["scheduledAt"], rows[0]["scheduledAt"]);
        let request = &row["identity"]["request"];
        assert!(requests.insert(request.as_str().unwrap()));
        let version = if index == 2 { 2 } else { 1 };
        assert!(log.iter().any(|entry| entry["request"] == *request
            && entry["user"] == user.id
            && entry["version"] == version));
    }
    let elapsed = |a: usize, b: usize| {
        rows[b]["start"].as_f64().unwrap() - rows[a]["start"].as_f64().unwrap()
    };
    assert!(
        elapsed(0, 1) >= 0.95 && elapsed(1, 2) >= 4.95,
        "retry too early: {rows:?}"
    );
    private(&json!(log).to_string());
    private(
        &logs(&vm.api_as(&installer()), APP, "")
            .expect_status(200)
            .text(),
    );
    for line in vm.lines() {
        private(&line.raw);
    }
}

fn pause_retry(api: &Api<'_>, job: &str, spent: usize) -> Value {
    let pending = wait::poll_until(
        WITHIN,
        POLL,
        || find(jobs(api), job),
        |j| j["state"] == "queued" && j["last_run"]["attempt"] == spent,
    );
    assert_eq!(pending["last_run"]["attempt"], spent, "{pending}");
    assert_eq!(pending["last_run"]["state"], "failed", "{pending}");
    let paused = change(api, job, "pause", "paused");
    assert_eq!(paused.get("next_at"), Some(&Value::Null));
    assert_eq!(paused["last_run"], pending["last_run"]);
    pending
}

/// Compare the Application's committed observation to the *original* due
/// instant. Both timestamps come from Postgres, measured in microseconds.
fn check_retry_start(db: &OwnDatabase, pending: &Value, resumed: &Value, spent: usize) {
    let rows = attempts(db, spent + 1);
    let retry = &rows[spent];
    assert_eq!(retry["attempt"], spent + 1);
    assert_eq!(retry["id"], pending["last_run"]["id"]);
    assert_eq!(retry["scheduledAt"], rows[0]["scheduledAt"]);
    assert_ne!(retry["identity"]["request"], pending["last_run"]["request"]);
    let due = admin::micros(pending["next_at"].as_str().unwrap()).unwrap();
    let starts = db.column(
        "SELECT (extract(epoch FROM started) * 1000000)::bigint
                            FROM attempts ORDER BY seq",
    );
    let started = starts[spent].parse::<i128>().unwrap();
    assert!(
        started >= due,
        "attempt {} ran {} µs early, pending {pending}, resumed {resumed}",
        spent + 1,
        due - started
    );
    assert_eq!(resumed["last_run"], pending["last_run"]);
}

#[test]
fn immediate_resume_cannot_shorten_the_five_second_backoff() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"fail"}));
    let pending = pause_retry(&api, id(&job), 2);
    let resumed = change(&api, id(&job), "resume", "queued");
    check_retry_start(&db, &pending, &resumed, 2);
    assert_eq!(resumed["next_at"], pending["next_at"]);
}

#[test]
fn immediate_resume_cannot_shorten_the_one_second_backoff() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"retry"}));
    let pending = pause_retry(&api, id(&job), 1);
    let resumed = change(&api, id(&job), "resume", "queued");
    check_retry_start(&db, &pending, &resumed, 1);
    assert_eq!(resumed["next_at"], pending["next_at"]);
}

#[test]
fn repeating_pause_and_resume_across_restart_keeps_the_original_deadline() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"fail"}));
    let pending = pause_retry(&api, id(&job), 2);
    let first = change(&api, id(&job), "resume", "queued");
    assert_eq!(first["next_at"], pending["next_at"]);
    pause_retry(&api, id(&job), 2);
    let vm = vm.restart();
    let api = vm.api_as(&alice());
    assert_eq!(
        find(jobs(&api), id(&job)).get("next_at"),
        Some(&Value::Null)
    );
    let resumed = change(&api, id(&job), "resume", "queued");
    check_retry_start(&db, &pending, &resumed, 2);
    assert_eq!(resumed["next_at"], pending["next_at"]);
}

#[test]
fn an_overdue_retry_is_ready_on_resume_without_another_backoff() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"fail"}));
    let pending = pause_retry(&api, id(&job), 2);
    wait_past(Instant::now(), Duration::from_secs(5));
    assert_eq!(observe(&db).len(), 2);
    let began = Instant::now();
    let resumed = change(&api, id(&job), "resume", "queued");
    check_retry_start(&db, &pending, &resumed, 2);
    // Allow ordinary scheduler and rig delays, short of another 5 s wait.
    assert!(
        began.elapsed() < Duration::from_secs(4),
        "resumed {resumed}"
    );
}

#[test]
fn a_recurring_retry_does_not_wait_for_a_new_schedule_interval() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"retry","every_seconds":7}));
    let pending = pause_retry(&api, id(&job), 1);
    let began = Instant::now();
    let resumed = change(&api, id(&job), "resume", "queued");
    check_retry_start(&db, &pending, &resumed, 1);
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "resumed {resumed}"
    );
    assert_eq!(resumed["next_at"], pending["next_at"]);
    change(&api, id(&job), "cancel", "cancelled");
}

#[test]
fn a_paused_recurring_retry_from_v0_1_8_without_a_deadline_is_due_on_resume() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let sql = admin::platform_sql(&vm);
    let job = submit(&api, &json!({"name":"retry","every_seconds":3600}));
    // Bring the first tick forward. An hour between ticks makes waiting for
    // a new interval distinguishable from dispatching the pending retry.
    sql.batch("UPDATE jobs SET next_at=now()");
    let pending = pause_retry(&api, id(&job), 1);
    let changed = sql.batch(
        "UPDATE jobs SET next_at=NULL, check_after=NULL
         WHERE state='paused' AND retry RETURNING 1",
    );
    assert_eq!(changed.len(), 1);
    let vm = vm.restart();
    let api = vm.api_as(&alice());
    let resumed = change(&api, id(&job), "resume", "queued");
    let due = admin::micros(resumed["next_at"].as_str().unwrap()).unwrap();
    let now = sql
        .value("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
        .unwrap()
        .parse::<i128>()
        .unwrap();
    assert!(due <= now, "legacy retry delayed on resume: {resumed}");
    let rows = attempts(&db, 2);
    assert_eq!(rows[1]["attempt"], 2);
    assert_eq!(rows[1]["id"], pending["last_run"]["id"]);
    assert_eq!(rows[1]["scheduledAt"], rows[0]["scheduledAt"]);
    change(&api, id(&job), "cancel", "cancelled");
}

#[test]
fn cancelling_a_paused_retry_discards_its_deadline_payload_and_authority() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let payload = json!({"key":"discard"}).to_string();
    let job = submit(&api, &json!({"name":"retry","payload_json":payload}));
    pause_retry(&api, id(&job), 1);
    change(&api, id(&job), "cancel", "cancelled");
    let sql = admin::platform_sql(&vm);
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM jobs WHERE state='cancelled'
          AND next_at IS NULL AND check_after IS NULL AND payload_json IS NULL
          AND stand_in_groups IS NULL AND session_id IS NULL AND tool_digest IS NULL"
        )
        .as_deref(),
        Some("1")
    );
    assert_eq!(observe(&db).len(), 1);
}

#[test]
fn a_cancelled_retry_stays_cancelled_while_another_users_retry_succeeds() {
    let (vm, db) = installed();
    let alice = vm.api_as(&alice());
    let bob = vm.api_as(&bob());
    let cancel = submit(&alice, &json!({"name":"retry"}));
    attempts(&db, 1);
    change(&alice, id(&cancel), "cancel", "cancelled");
    let keep = submit(&bob, &json!({"name":"retry"}));
    let success = state(&bob, id(&keep), "succeeded");
    let rows = observe(&db);
    assert_eq!(rows.len(), 3);
    assert_eq!(find(jobs(&alice), id(&cancel))["state"], "cancelled");
    for row in &rows[1..] {
        assert_identity(row, keep["user"].as_str().unwrap());
        assert_eq!(row["id"], success["last_run"]["id"]);
    }
    assert_eq!(rows[1]["attempt"], 1);
    assert_eq!(rows[2]["attempt"], 2);
}

#[test]
fn missed_ticks_coalesce_and_keep_the_first_due_instant_to_the_microsecond() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"digest","every_seconds":3600}));
    let sql = admin::platform_sql(&vm);
    // Miss five hourly ticks, with leading zeros in the original fraction.
    let due = sql.value(
        "UPDATE jobs SET next_at = date_trunc('hour', now()) - interval '5 hours' + interval '7 microseconds'
         RETURNING to_char(next_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    ).unwrap();
    let rows = attempts(&db, 1);
    assert_eq!(rows[0]["scheduledAt"], due);
    let next = state(&api, id(&job), "queued");
    assert_eq!(next["last_run"]["id"], rows[0]["id"]);
    let due = admin::micros(next["next_at"].as_str().unwrap()).unwrap();
    let started = db.column("SELECT (extract(epoch FROM started)*1000000)::bigint FROM attempts");
    assert_eq!(started.len(), 1);
    assert!(due >= started[0].parse::<i128>().unwrap() + 3_600_000_000);
    assert!(
        sql.value("SELECT 1 FROM jobs WHERE next_at<=clock_timestamp()+interval '1 hour'")
            .is_some()
    );
    change(&api, id(&job), "cancel", "cancelled");
}

/// Only in this test's disposable platform database. Leave unrelated checks intact.
fn allow_damaged_number(sql: &blackbox::sql::Sql, column: &str) {
    let constraint = sql
        .value(&format!(
            "SELECT quote_ident(c.conname)
           FROM pg_constraint c JOIN pg_attribute a ON a.attrelid=c.conrelid
          WHERE c.conrelid='public.jobs'::regclass AND c.contype='c'
            AND a.attname='{column}' AND c.conkey=ARRAY[a.attnum]",
        ))
        .expect("check on the Job column");
    sql.batch(&format!(
        "ALTER TABLE public.jobs DROP CONSTRAINT {constraint}"
    ));
}

#[test]
fn an_invalid_stored_interval_is_not_listed_as_a_valid_schedule() {
    let (vm, _) = installed();
    let api = vm.api_as(&alice());
    submit(&api, &json!({"name":"digest","every_seconds":3600}));
    let sql = admin::platform_sql(&vm);
    allow_damaged_number(&sql, "every_seconds");
    // The only Job is an hour away, so zero cannot repeat even while red.
    for seconds in [0, -1, 31536001] {
        assert_eq!(
            sql.batch(&format!(
                "UPDATE jobs SET every_seconds={seconds} RETURNING 1"
            ))
            .len(),
            1
        );
        let answer = api.get(JOBS);
        assert!(
            (500..600).contains(&answer.status),
            "listed {seconds}: {}",
            answer.describe()
        );
    }
}

#[derive(Clone, Copy)]
enum Damage {
    Name,
    Interval,
}

#[test]
fn damaged_names_neither_dispatch_nor_hold_up_other_users_after_restart() {
    recover_damaged_jobs(Damage::Name);
}

#[test]
fn damaged_intervals_neither_dispatch_nor_hold_up_other_users_after_restart() {
    recover_damaged_jobs(Damage::Interval);
}

fn recover_damaged_jobs(damage: Damage) {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let sql = admin::platform_sql(&vm);
    let options = vm.options().clone().platform(vm.platform());
    submit(&api, &json!({"name":"digest","every_seconds":3600}));
    submit(&api, &json!({"name":"slow"}));
    let started = attempts(&db, 1);
    assert!(started[0]["end"].is_null());
    drop(vm);

    // Use a real interrupted execution. Advance both deadlines in the
    // private platform database while the scheduler is stopped.
    let (queued, running) = match damage {
        Damage::Name => ("name='Bad'", "name='slow/bad'"),
        Damage::Interval => {
            allow_damaged_number(&sql, "every_seconds");
            // While red both can run, but neither recurs for over a year.
            ("every_seconds=31536001", "every_seconds=31536001")
        }
    };
    for update in [
        format!(
            "UPDATE jobs SET {queued}, next_at=now() - interval '1 second'
         WHERE name='digest' AND state='queued' RETURNING 1"
        ),
        format!(
            "UPDATE jobs SET {running}, lease_until=now() - interval '1 second'
         WHERE name='slow' AND state='running' RETURNING 1"
        ),
    ] {
        assert_eq!(sql.batch(&update).len(), 1);
    }

    let vm = Vm::start(&options);
    let api = vm.api_as(&bob());
    let valid = submit(&api, &json!({"name":"transcribe"}));
    state(&api, id(&valid), "succeeded");
    // Read the rows directly because a malformed Job may prevent listing.
    // A third observation already proves one of the damaged rows ran.
    let blocked = wait::poll_until(
        WITHIN,
        POLL,
        || sql.value("SELECT count(*) FROM jobs WHERE state='blocked' AND lease_until IS NULL"),
        |count| count.as_deref() == Some("2") || observe(&db).len() > 2,
    );
    let rows = observe(&db);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0], started[0]);
    assert_eq!(rows[1]["name"], "transcribe");
    assert_identity(&rows[1], &bob().id);
    assert_eq!(blocked.as_deref(), Some("2"));
    if matches!(damage, Damage::Interval) {
        assert_eq!(
            sql.value(
                "SELECT count(*) FROM jobs WHERE state='blocked'
                    AND reason='application-unavailable' AND every_seconds=31536001"
            )
            .as_deref(),
            Some("2")
        );
    }
}

#[test]
fn malformed_identifiers_and_attempts_are_not_listed_as_valid_work() {
    let (vm, _) = installed();
    let api = vm.api_as(&alice());
    let once = submit(&api, &json!({"name":"digest"}));
    state(&api, id(&once), "succeeded");
    let sql = admin::platform_sql(&vm);
    allow_damaged_number(&sql, "attempt");
    sql.batch("CREATE TEMP TABLE original AS TABLE jobs");
    for damage in [
        "id='broken'",
        "run_id='broken'",
        "request='broken'",
        "attempt=0",
        "attempt=4",
    ] {
        sql.batch(&format!("UPDATE jobs SET {damage}"));
        let answer = api.get(JOBS);
        assert!(
            (500..600).contains(&answer.status),
            "listed {damage}: {}",
            answer.describe()
        );
        sql.batch(
            "UPDATE jobs SET (id, run_id, request, attempt) =
                   (SELECT id, run_id, request, attempt FROM original)",
        );
    }
}

#[test]
fn damaged_or_exhausted_retries_do_not_dispatch() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let once = submit(&api, &json!({"name":"retry"}));
    attempts(&db, 1);
    state(&api, id(&once), "queued");
    check_damaged_attempts(vm, &db, "attempt=3");
}

#[test]
fn expired_workers_with_damaged_identifiers_or_attempts_do_not_dispatch() {
    let (vm, db) = installed();
    submit(&vm.api_as(&alice()), &json!({"name":"slow"}));
    let started = attempts(&db, 1);
    assert!(started[0]["end"].is_null());
    check_damaged_attempts(vm, &db, "lease='broken'");
}

fn check_damaged_attempts(vm: Vm, db: &OwnDatabase, extra_damage: &str) {
    let sql = admin::platform_sql(&vm);
    let options = vm.options().clone().platform(vm.platform());
    drop(vm);
    allow_damaged_number(&sql, "attempt");
    sql.batch("CREATE TEMP TABLE original AS TABLE jobs; DELETE FROM jobs");
    // Give each damaged row a fresh identity but the same real retry or
    // interrupted state. At most one one-off per case, even while red.
    // The fixture succeeds immediately or after one failure on attempt 1.
    let cases = [
        "id='broken'",
        "run_id='broken'",
        "request='broken'",
        "revision=-1",
        "attempt=0",
        "attempt=4",
        "tool_digest=decode('ab','hex'), stand_in_groups=NULL",
        "payload_json=NULL",
        "scheduled_at=NULL",
        "request=NULL",
        "outcome='succeeded'",
        "attempt=NULL, run_id=NULL, request=NULL, outcome=NULL, scheduled_at=NULL",
        extra_damage,
    ];
    for damage in cases {
        let created = sql.value(
            "INSERT INTO jobs (id, application, user_id, name, stand_in_groups, payload_json,
                               state, next_at, run_id, scheduled_at, request, attempt, outcome,
                               retry, lease, lease_until, revision)
             SELECT gen_random_uuid()::text, application, user_id, name, stand_in_groups, payload_json,
                    state, next_at - interval '1 minute', gen_random_uuid()::text, scheduled_at,
                    gen_random_uuid()::text, attempt, outcome, retry,
                    CASE WHEN lease IS NOT NULL THEN gen_random_uuid()::text END,
                    lease_until - interval '1 day', revision
             FROM original RETURNING seq",
        ).unwrap();
        assert_eq!(
            sql.batch(&format!(
                "UPDATE jobs SET {damage} WHERE seq={created} RETURNING 1"
            ))
            .len(),
            1
        );
    }
    let counters = || sql.batch("SELECT seq, attempt FROM jobs WHERE user_id='alice' ORDER BY seq");
    let attempts_before = counters();
    assert_eq!(attempts_before.len(), cases.len());
    let vm = Vm::start(&options);
    let api = vm.api_as(&bob());
    let valid = submit(&api, &json!({"name":"digest"}));
    state(&api, id(&valid), "succeeded");
    let settled = wait::poll_until(
        WITHIN,
        POLL,
        || {
            sql.batch("SELECT seq FROM jobs WHERE state='blocked' AND lease IS NULL AND lease_until IS NULL")
        },
        |rows| rows.len() == cases.len() || observe(db).len() > 2,
    );
    let rows = observe(db);
    assert_eq!(
        rows.len(),
        2,
        "a damaged Job reached Application code: {rows:?}"
    );
    assert_identity(&rows[1], &bob().id);
    assert_eq!(
        settled.len(),
        cases.len(),
        "some damaged Jobs still hold a slot"
    );
    assert_eq!(
        counters(),
        attempts_before,
        "a damaged Job spent an attempt"
    );
}

/// The first transaction has committed, but the handler is still waiting
/// before it can mark the effect finished.
fn disable_after_effect(vm: &Vm, db: &OwnDatabase) -> String {
    let api = vm.api_as(&alice().in_groups(&["original"]));
    let payload = json!({"key":"deduplicate"}).to_string();
    let job = submit(&api, &json!({"name":"slow","payload_json":payload}));
    let first = attempts(db, 1);
    assert!(first[0]["end"].is_null());
    admin::disable_ok(vm, APP);
    let blocked = state(&api, id(&job), "blocked");
    assert_eq!(blocked["last_run"]["id"], first[0]["id"]);
    assert_eq!(blocked["last_run"]["attempt"], 1);
    admin::enable_ok(vm, APP);
    id(&job).to_owned()
}

fn assert_retried_effect(vm: &Vm, db: &OwnDatabase, job: &str, groups: &[&str]) {
    let finished = state(&vm.api_as(&alice()), job, "succeeded");
    let rows = observe(db);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0]["end"].is_null());
    assert!(rows[1]["end"].is_number());
    assert_eq!(rows[0]["groups"], json!(["original"]));
    assert_eq!(rows[1]["groups"], json!(groups));
    for (index, row) in rows.iter().enumerate() {
        assert_identity(row, &alice().id);
        assert_eq!(row["key"], "deduplicate");
        assert_eq!(row["id"], rows[0]["id"]);
        assert_eq!(row["scheduledAt"], rows[0]["scheduledAt"]);
        assert_eq!(row["attempt"], index + 1);
    }
    assert_ne!(
        rows[0]["identity"]["request"],
        rows[1]["identity"]["request"]
    );
    assert_eq!(finished["last_run"]["id"], rows[0]["id"]);
    assert_eq!(finished["last_run"]["attempt"], 2);
    assert_eq!(
        finished["last_run"]["request"],
        rows[1]["identity"]["request"]
    );
}

#[test]
fn only_owner_resume_after_disable_retries_the_same_one_off_effect() {
    let (vm, db) = installed();
    let job = disable_after_effect(&vm, &db);
    let interrupted = observe(&db);
    assert_job_request(
        &vm,
        &interrupted[0]["identity"]["request"],
        &alice().id,
        503,
    );
    let owner = vm.api_as(&alice().in_groups(&["refreshed"]));
    assert_api_error(
        &vm.api_as(&bob())
            .post(&format!("{JOBS}/{job}"), &json!({"action":"resume"})),
        404,
        "not-found",
    );
    // Check past the ordinary first retry deadline, while enabled.
    wait::rounds(15, POLL, |_| {
        assert_eq!(find(jobs(&owner), &job)["state"], "blocked");
    });
    assert_eq!(observe(&db).len(), 1);
    change(&owner, &job, "resume", "queued");
    assert_retried_effect(&vm, &db, &job, &["refreshed"]);
}

#[test]
fn a_blocked_one_off_from_v0_1_8_keeps_its_occurrence_after_resume() {
    let (vm, db) = installed();
    let job = disable_after_effect(&vm, &db);
    let sql = admin::platform_sql(&vm);
    assert_eq!(
        sql.batch("UPDATE jobs SET retry=false WHERE state='blocked' RETURNING 1")
            .len(),
        1
    );
    let vm = vm.restart();
    change(&vm.api_as(&alice()), &job, "resume", "queued");
    assert_retried_effect(&vm, &db, &job, &[]);
}

#[test]
fn restarting_after_v0_1_8_resumed_a_one_off_keeps_its_occurrence() {
    let (vm, db) = installed();
    let job = disable_after_effect(&vm, &db);
    let options = vm.options().clone().platform(vm.platform());
    let sql = admin::platform_sql(&vm);
    drop(vm);
    // The old resume cleared retry even with a previous run. Stop before
    // changing the row so only the restarted program can see it queued.
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET retry=false, state='queued', reason=NULL,
                next_at=now(), revision=revision+1 WHERE state='blocked' RETURNING 1"
        )
        .len(),
        1
    );
    let vm = Vm::start(&options);
    assert_retried_effect(&vm, &db, &job, &["original"]);
}

#[test]
fn a_spent_blocked_one_off_from_v0_1_8_can_only_be_cancelled() {
    let (vm, db) = installed();
    let job = disable_after_effect(&vm, &db);
    let sql = admin::platform_sql(&vm);
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET retry=false, attempt=3
                    WHERE state='blocked' RETURNING 1"
        )
        .len(),
        1
    );
    let vm = vm.restart();
    let owner = vm.api_as(&alice());
    let refusal = owner.post(&format!("{JOBS}/{job}"), &json!({"action":"resume"}));
    refusal.expect_status(400);
    assert_eq!(find(jobs(&owner), &job)["state"], "blocked");
    change(&owner, &job, "cancel", "cancelled");
    assert_eq!(observe(&db).len(), 1);
}

#[test]
fn disabling_before_the_third_attempt_leaves_that_attempt_available() {
    let (vm, db) = installed();
    let owner = vm.api_as(&alice());
    let job = submit(&owner, &json!({"name":"fail"}));
    let before = attempts(&db, 2);
    let pending = state(&owner, id(&job), "queued");
    assert_eq!(pending["last_run"]["attempt"], 2);
    admin::disable_ok(&vm, APP);
    let blocked = state(&owner, id(&job), "blocked");
    assert_eq!(blocked["last_run"]["attempt"], 2);
    assert_eq!(observe(&db), before);
    admin::enable_ok(&vm, APP);
    change(&owner, id(&job), "resume", "queued");
    let failed = state(&owner, id(&job), "failed");
    let rows = observe(&db);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["id"], before[0]["id"]);
    assert_eq!(rows[2]["scheduledAt"], before[0]["scheduledAt"]);
    assert_eq!(rows[2]["attempt"], 3);
    assert_eq!(
        failed["last_run"]["request"],
        rows[2]["identity"]["request"]
    );
}

fn hold_third_attempt(vm: &Vm, db: &OwnDatabase) -> (Value, Vec<Value>) {
    let payload = json!({"key":"hold-third"}).to_string();
    let job = submit(
        &vm.api_as(&alice()),
        &json!({"name":"fail","payload_json":payload}),
    );
    let started = attempts(db, 3);
    assert_eq!(started[2]["attempt"], 3);
    (job, started)
}

fn assert_exhausted(vm: &Vm, db: &OwnDatabase, job: &Value, started: &[Value]) {
    let sql = admin::platform_sql(vm);
    let api = vm.api_as(&alice());
    let failed = wait::poll_until(
        WITHIN,
        POLL,
        || find(jobs(&api), id(job)),
        |j| matches!(j["state"].as_str(), Some("failed" | "blocked")),
    );
    assert_eq!(failed["state"], "failed", "{failed}");
    assert!(failed["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert_eq!(failed["last_run"]["attempt"], 3);
    assert_eq!(failed["last_run"]["id"], started[2]["id"]);
    assert_eq!(
        failed["last_run"]["request"],
        started[2]["identity"]["request"]
    );
    assert_eq!(failed.get("next_at"), Some(&Value::Null));
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM jobs WHERE lease IS NULL AND lease_until IS NULL
             AND stand_in_groups IS NULL AND session_id IS NULL AND tool_digest IS NULL
             AND payload_json IS NULL"
        )
        .as_deref(),
        Some("1")
    );
    assert_eq!(observe(db), started);
}

#[test]
fn disabling_during_the_third_attempt_exhausts_the_one_off() {
    let (vm, db) = installed();
    let (job, started) = hold_third_attempt(&vm, &db);
    admin::disable_ok(&vm, APP);
    assert_exhausted(&vm, &db, &job, &started);
    admin::enable_ok(&vm, APP);
    vm.api_as(&alice())
        .post(&format!("{JOBS}/{}", id(&job)), &json!({"action":"resume"}))
        .expect_status(400);
    assert_eq!(observe(&db), started);
}

#[test]
fn an_expired_third_attempt_finishes_without_a_fourth_dispatch() {
    let (vm, db) = installed();
    let sql = admin::platform_sql(&vm);
    let options = vm.options().clone().platform(vm.platform());
    let (job, started) = hold_third_attempt(&vm, &db);
    drop(vm);
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET lease_until=now() - interval '1 second'
                          WHERE state='running' AND attempt=3 RETURNING 1"
        )
        .len(),
        1
    );
    let vm = Vm::start(&options);
    assert_exhausted(&vm, &db, &job, &started);
}

#[test]
fn an_interrupted_execution_is_recovered_with_the_same_run_id() {
    let (vm, db) = installed();
    let job = submit(&vm.api_as(&alice()), &json!({"name":"slow"}));
    let started = attempts(&db, 1);
    assert!(started[0]["end"].is_null());
    let vm = vm.restart();
    let api = vm.api_as(&alice());
    // Allow for the old worker's lease as well as the new execution.
    let recovered = wait::poll_until(
        Duration::from_secs(120),
        Duration::from_millis(300),
        || find(jobs(&api), id(&job)),
        |current| current["state"] == "succeeded",
    );
    assert_eq!(recovered["state"], "succeeded", "{recovered}");
    let rows = observe(&db);
    assert!(rows.len() >= 2 && rows.len() <= 3);
    assert!(rows.last().unwrap()["end"].is_number());
    for row in &rows {
        assert_eq!(row["id"], started[0]["id"]);
        assert_eq!(row["identity"]["user_id"], alice().id);
    }
}

#[test]
fn revoking_sharing_stops_the_retry_and_the_owner_can_still_cancel() {
    let (vm, db) = installed();
    let api = vm.api_as(&bob());
    let job = submit(&api, &json!({"name":"retry"}));
    attempts(&db, 1);
    vm.api_as(&installer())
        .change_sharing(APP, &remove(&[everyone()]))
        .expect_status(200);
    state(&api, id(&job), "blocked");
    let refused = api.post(JOBS, &json!({"name":"digest"}));
    assert!((400..500).contains(&refused.status));
    change(&api, id(&job), "cancel", "cancelled");
    assert_eq!(observe(&db).len(), 1);
}

#[test]
fn recurring_work_stops_when_disabled_or_no_longer_declared_and_does_not_resume_itself() {
    let (vm, db) = installed();
    let api = vm.api_as(&bob());
    let schedule = submit(&api, &json!({"name":"digest","every_seconds":1}));
    let job = id(&schedule);
    let first = attempts(&db, 1);
    assert_identity(&first[0], &bob().id);
    admin::disable_ok(&vm, APP);
    state(&api, job, "blocked");
    admin::enable_ok(&vm, APP);
    wait_past(Instant::now(), Duration::from_secs(1));
    assert_eq!(observe(&db).len(), 1);
    change(&api, job, "resume", "queued");
    attempts(&db, 2);
    let mut version = version_body_of(fixture());
    version["declared_access"]["jobs"] = json!(["transcribe"]);
    vm.api_as(&installer())
        .send_version_verified(APP, &version)
        .expect_status(201);
    state(&api, job, "blocked");
    assert_eq!(observe(&db).len(), 2);
}

#[test]
fn a_grant_is_checked_at_each_scheduled_operation() {
    let s = Scenario::start();
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "read");
    let project = checked_project("jobs-shared");
    pulled_by_hand(&project, RESOURCE);
    project
        .write(
            "manifest.ts",
            &MANIFEST.replace(
                "resources: {}",
                r#"resources: { devops: { kind: "postgres", access: "read" } }"#,
            ),
        )
        .write("src/index.ts", include_str!("../fixtures/jobs/shared.ts"));
    sdk::install(&s.vm, &sdk::build(&project.dir).unwrap());
    let user = alice().in_groups(&[READERS]);
    let api = s.vm.api_as(&user);
    let job = submit(&api, &json!({"name":"digest","every_seconds":1}));
    let operation = |outcome: &str| {
        wait::until(outcome, WITHIN, POLL, || {
            s.log().into_iter().find(|entry| {
                entry["application"] == APP
                    && entry["user"] == user.id
                    && entry["resource"] == RESOURCE
                    && entry["operation"] == "query"
                    && entry["outcome"] == outcome
            })
        })
    };
    let allowed = operation("allowed");
    revoke(&s.admin(), RESOURCE, READERS).expect_status(200);
    let refused = operation("refused");
    assert_eq!(refused["reason"], "no-grant");
    assert_ne!(allowed["request"], refused["request"]);
    change(&api, id(&job), "cancel", "cancelled");
}

#[test]
fn pausing_a_running_one_off_is_refused_so_resume_cannot_replay_the_effect() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"slow"}));
    let first = attempts(&db, 1);
    assert!(first[0]["end"].is_null());
    assert_eq!(find(jobs(&api), id(&job))["state"], "running");
    let path = format!("{JOBS}/{}", id(&job));
    let pause = api.post(&path, &json!({"action":"pause"}));
    assert!((400..500).contains(&pause.status), "{}", pause.describe());
    let done = state(&api, id(&job), "succeeded");
    assert_eq!(done["last_run"]["id"], first[0]["id"]);
    let resume = api.post(&path, &json!({"action":"resume"}));
    assert!((400..500).contains(&resume.status), "{}", resume.describe());
    let rows = observe(&db);
    assert_eq!(rows.len(), 1);
    assert!(rows[0]["end"].is_number());
}

#[test]
fn ticks_do_not_overlap_and_pause_and_cancel_hold_across_due_times() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let began = Instant::now();
    let schedule = submit(&api, &json!({"name":"slow","every_seconds":1}));
    let job = id(&schedule);
    assert_eq!(schedule["state"], "queued");
    assert!(parse_rfc3339(schedule["next_at"].as_str().unwrap()).is_some());
    let first = attempts(&db, 1);
    assert!(
        began.elapsed() >= Duration::from_millis(950),
        "immediate first tick"
    );
    assert_eq!(first[0]["scheduledAt"], schedule["next_at"]);
    let rows = attempts(&db, 2);
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    assert!(rows[0]["end"].as_f64().unwrap() <= rows[1]["start"].as_f64().unwrap());
    change(&api, job, "pause", "paused");
    wait_past(Instant::now(), Duration::from_secs(3));
    assert_eq!(observe(&db).len(), 2);
    assert_eq!(find(jobs(&api), job)["state"], "paused");
    change(&api, job, "resume", "queued");
    attempts(&db, 3);
    change(&api, job, "cancel", "cancelled");
    wait_past(Instant::now(), Duration::from_secs(3));
    assert_eq!(observe(&db).len(), 3);
    assert_eq!(find(jobs(&api), job)["state"], "cancelled");
}

#[test]
fn a_resumed_tick_waits_for_the_previous_worker_without_losing_its_due_time() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"slow","every_seconds":1}));
    let first = attempts(&db, 1);
    assert!(first[0]["end"].is_null());
    change(&api, id(&job), "pause", "paused");
    let resumed = change(&api, id(&job), "resume", "queued");
    let rows = attempts(&db, 2);
    assert!(rows[0]["end"].as_f64().unwrap() <= rows[1]["start"].as_f64().unwrap());
    assert_eq!(rows[1]["scheduledAt"], resumed["next_at"]);
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    assert_eq!(rows[1]["attempt"], 1);
    change(&api, id(&job), "cancel", "cancelled");
    let sql = admin::platform_sql(&vm);
    wait::until("cancelled worker finishing", WITHIN, POLL, || {
        sql.value(
            "SELECT 1 FROM jobs WHERE state='cancelled' AND lease IS NULL
                   AND lease_until IS NULL AND next_at IS NULL",
        )
    });
    let rows = observe(&db);
    assert_eq!(rows.len(), 2);
    assert!(rows[1]["end"].is_number());
}

#[test]
fn a_late_completion_cannot_release_or_change_a_replacement_lease() {
    let (vm, db) = installed();
    let sql = admin::platform_sql(&vm);
    let job = submit(&vm.api_as(&alice()), &json!({"name":"slow"}));
    let first = attempts(&db, 1);
    // Change the reservation alone. A check of the revision alone would
    // still let the old worker end the replacement's attempt.
    let replacement = sql
        .value(
            "UPDATE jobs SET lease=gen_random_uuid()::text, lease_until=now()+interval '2 minutes'
         WHERE state='running' RETURNING to_jsonb(jobs)::text",
        )
        .expect("replace the reservation during execution");
    vm.wait_for_record("old worker answered", |r| {
        r["event"] == "request" && r["request"] == first[0]["identity"]["request"]
    });
    // Settlement follows the request record. Keep checking across several
    // scheduler polls, with no replacement worker actually running here.
    wait::rounds(10, POLL, |_| {
        let unchanged = sql
            .try_with_params(
                "SELECT 1 FROM jobs WHERE id=$1 AND to_jsonb(jobs)::text=$2",
                &[id(&job), &replacement],
            )
            .unwrap();
        assert_eq!(unchanged, 1, "the old worker changed its replacement");
    });
    let rows = observe(&db);
    assert_eq!(rows.len(), 1);
    assert!(rows[0]["end"].is_number());
}

#[test]
fn management_during_execution_survives_restart_and_held_places_limit_other_work() {
    let (vm, db) = installed();
    let sql = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    let schedule = json!({"name":"slow","every_seconds":3600});
    let paused = submit(&api, &schedule);
    let cancelled = submit(&api, &schedule);
    let also_cancelled = submit(&api, &schedule);
    sql.batch("UPDATE jobs SET next_at=now()");
    let started = attempts(&db, 3);
    assert!(started.iter().all(|row| row["end"].is_null()));
    change(&api, id(&paused), "pause", "paused");
    for job in [&cancelled, &also_cancelled] {
        change(&api, id(job), "cancel", "cancelled");
    }
    // The fourth place is reserved before dispatch. Keep that schedule
    // well in the future so its handler cannot mask another observation.
    let reserved = submit(&api, &json!({"name":"digest","every_seconds":3600}));
    let options = vm.options().clone().platform(vm.platform());
    drop(vm);
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET lease_until=now()+interval '2 minutes'
         WHERE lease IS NOT NULL AND state IN ('paused','cancelled') RETURNING 1"
        )
        .len(),
        3
    );
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET lease=gen_random_uuid()::text, lease_until=now()+interval '2 minutes'
         WHERE state='queued' AND attempt IS NULL RETURNING 1"
        )
        .len(),
        1
    );
    let vm = Vm::start(&options);
    let other = vm.api_as(&bob());
    let ready = submit(&other, &json!({"name":"transcribe"}));
    wait::rounds(10, POLL, |_| {
        assert_eq!(find(jobs(&other), id(&ready))["state"], "queued");
    });
    assert_eq!(observe(&db), started, "a fifth worker ran");
    assert_eq!(
        sql.batch(
            "UPDATE jobs SET lease_until=now()-interval '1 second'
         WHERE lease IS NOT NULL RETURNING 1"
        )
        .len(),
        4
    );
    state(&other, id(&ready), "succeeded");
    wait::until("expired reservations released", WITHIN, POLL, || {
        sql.value("SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM jobs WHERE lease IS NOT NULL)")
    });
    let owner = vm.api_as(&alice());
    for (job, expected) in [
        (&paused, "paused"),
        (&cancelled, "cancelled"),
        (&also_cancelled, "cancelled"),
    ] {
        let current = find(jobs(&owner), id(job));
        assert_eq!(current["state"], expected);
        assert_eq!(current["last_run"]["attempt"], 1);
        assert_eq!(current.get("next_at"), Some(&Value::Null));
    }
    assert_eq!(find(jobs(&owner), id(&reserved))["state"], "queued");
    let rows = observe(&db);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_identity(&rows[3], &bob().id);
}

#[test]
fn trimming_cancelled_history_keeps_occupied_places_inside_the_bound() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let sql = admin::platform_sql(&vm);
    let occupied = submit(&api, &json!({"name":"slow","payload_json":"42"}));
    attempts(&db, 1);
    change(&api, id(&occupied), "cancel", "cancelled");
    let lease = sql
        .value(
            "UPDATE jobs SET ended_at=now()-interval '1 day'
         WHERE state='cancelled' AND payload_json IS NULL AND session_id IS NULL
           AND tool_digest IS NULL AND stand_in_groups IS NULL RETURNING lease",
        )
        .expect("cancellation retains only the worker's reservation");
    // Seed 99 later results in one statement. They are all terminal,
    // so none can run. Only the first real cancellation has a worker.
    sql.batch(
        "INSERT INTO jobs (id, application, user_id, name, state, ended_at, revision, retry)
        SELECT gen_random_uuid()::text, application, user_id, name, state,
               now()-n*interval '1 second', revision, false
        FROM jobs CROSS JOIN generate_series(1,99) AS n",
    );
    let oldest = sql
        .value("SELECT id FROM jobs WHERE lease IS NULL ORDER BY ended_at LIMIT 1")
        .unwrap();
    let extra = submit(&api, &json!({"name":"digest","every_seconds":3600}));
    change(&api, id(&extra), "cancel", "cancelled");
    let retained = jobs(&api);
    assert_eq!(retained.len(), 100);
    assert!(retained.iter().any(|j| id(j) == id(&occupied)));
    assert!(retained.iter().all(|j| id(j) != oldest));
    assert_eq!(
        sql.value("SELECT count(*) FROM jobs").as_deref(),
        Some("100")
    );
    assert_eq!(
        sql.value("SELECT lease FROM jobs WHERE lease IS NOT NULL"),
        Some(lease)
    );
    assert!(observe(&db)[0]["end"].is_null(), "worker already finished");
}

#[test]
fn a_cancelled_job_older_than_seven_days_is_not_visible_even_while_occupied() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let sql = admin::platform_sql(&vm);
    let old = submit(&api, &json!({"name":"slow"}));
    attempts(&db, 1);
    change(&api, id(&old), "cancel", "cancelled");
    let lease = sql
        .value("UPDATE jobs SET ended_at=now()-interval '8 days' RETURNING lease")
        .unwrap();
    let extra = submit(&api, &json!({"name":"digest","every_seconds":3600}));
    let cancelled = change(&api, id(&extra), "cancel", "cancelled");
    wait::rounds(6, POLL, |_| {
        assert_eq!(jobs(&api), std::slice::from_ref(&cancelled));
        assert_eq!(
            sql.value("SELECT lease FROM jobs WHERE lease IS NOT NULL")
                .as_ref(),
            Some(&lease)
        );
    });
    assert!(observe(&db)[0]["end"].is_null(), "worker already finished");
}

#[test]
fn concurrent_jobs_are_bounded_and_later_jobs_are_not_dropped() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let other = vm.api_as(&bob());
    for issuer in [&api, &other, &api, &other, &api, &other] {
        submit(issuer, &json!({"name":"slow"}));
    }
    for issuer in [&api, &other] {
        assert!(wait::eventually(WITHIN, || {
            let all = jobs(issuer);
            all.len() == 3 && all.iter().all(|j| j["state"] == "succeeded")
        }));
    }
    let rows = observe(&db);
    assert_eq!(rows.len(), 6);
    for row in &rows {
        let start = row["start"].as_f64().unwrap();
        let active = rows
            .iter()
            .filter(|r| r["start"].as_f64().unwrap() <= start && r["end"].as_f64().unwrap() > start)
            .count();
        assert!(active <= 4, "too many jobs at once: {active}");
    }
}

#[test]
fn the_ordinary_execution_time_limit_also_ends_a_job() {
    let (vm, db) = installed();
    limits::set(&vm, "request-time", 1);
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"slow"}));
    let failed = state(&api, id(&job), "failed");
    let rows = observe(&db);
    assert_eq!(rows.len(), 3);
    assert_eq!(failed["last_run"]["attempt"], 3);
    for (attempt, row) in (1..=3).zip(&rows) {
        assert_eq!(row["attempt"], attempt);
        assert_eq!(row["id"], failed["last_run"]["id"]);
        assert!(row["end"].is_null());
        let record = assert_job_request(&vm, &row["identity"]["request"], &alice().id, 500);
        assert_eq!(record["limit"], "time");
    }
    admin::wait_for_usage(&vm, APP, 3, 1);
}

#[test]
fn live_job_capacity_is_per_user_shared_with_enqueue_and_returned_on_cancellation() {
    let (vm, _) = installed();
    let api = vm.api_as(&alice());
    let body = json!({"name":"digest","every_seconds":3600});
    let mut ids = Vec::new();
    for _ in 0..100 {
        ids.push(id(&submit(&api, &body)).to_owned());
    }
    assert_api_error(&api.post(JOBS, &body), 409, "too-many");
    enqueue(&vm, &alice(), &Value::Null).expect_status(403);
    assert_eq!(jobs(&api).len(), 100);
    submit(&vm.api_as(&bob()), &body);
    change(&api, &ids[0], "cancel", "cancelled");
    ids.push(id(&submit(&api, &body)).to_owned());
    assert_api_error(&api.post(JOBS, &body), 409, "too-many");
    for job in &ids[1..] {
        change(&api, job, "cancel", "cancelled");
    }
    assert!(wait::eventually(WITHIN, || jobs(&api).len() <= 100));
    assert_eq!(jobs(&vm.api_as(&bob())).len(), 1);
}

fn connected() -> (Installation, OwnDatabase) {
    let at = Installation::start_with(&[], &[ada()], &["--session-renewal", "2"]);
    let credential = at.tool_credential_for(ADA);
    let db = install_jobs(&at, &credential);
    (at, db)
}

fn install_jobs(at: &Installation, credential: &str) -> OwnDatabase {
    post_as_tool(at, credential, "/v1/applications", &json!({"name":APP})).expect_status(201);
    blackbox::sessions::send_tool_version_verified(
        at,
        credential,
        APP,
        &version_body_of(fixture()),
    )
    .expect_status(201);
    own(&at.vm, APP)
}

/// Ada owns the Application. Grace can open it only through devops.
fn shared_jobs() -> (Installation, OwnDatabase) {
    let at = Installation::start(&[]);
    let owner = at.tool_credential_for(ADA);
    let db = install_jobs(&at, &owner);
    post_as_tool(
        &at,
        &owner,
        &format!("/v1/applications/{APP}/sharing"),
        &add(&[group("devops")]),
    )
    .expect_status(200);
    (at, db)
}

#[test]
fn a_tool_credential_cannot_enqueue_at_an_application_address_or_override_the_browser() {
    let (at, db) = shared_jobs();
    let tool = at.tool_credential_for(ADA);
    let list_owner_jobs = || list(&bearer(&at.vm, JOBS, &tool).send());
    assert!(list_owner_jobs().is_empty());
    let url = at.app_url(APP, "/enqueue");
    let mut browser = at.browser_as(GRACE);
    let request = browser
        .request("GET", &url)
        .header("accept", "application/json")
        .bearer(&tool);
    browser.send(&url, &request).expect_status(401);
    assert!(
        admin::platform_sql(&at.vm)
            .value("SELECT 1 FROM jobs")
            .is_none()
    );

    at.sign_in(&mut browser, APP, "/");
    let request = browser
        .request("GET", &url)
        .header("accept", "application/json")
        .bearer(&tool);
    let job = browser.send(&url, &request).expect_status(200).json();
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], GRACE);
    assert!(list_owner_jobs().is_empty());
    let grace = at.tool_credential_for(GRACE);
    let accepted = find(list(&bearer(&at.vm, JOBS, &grace).send()), id(&job));
    assert_eq!(accepted["user"], GRACE);
    at.assert_none_in_log(&[tool, grace], "foreground enqueue");
}

#[test]
fn tool_sign_out_blocks_its_schedule_even_with_another_live_login_until_resume() {
    let (at, db) = connected();
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let credential = machine.kept_credential(&at.vm);
    let observer = at.tool_credential_for(ADA);
    let schedule = machine
        .run(&["jobs", "schedule", APP, "digest", "--every", "2", "--json"])
        .ok_json();
    let job = id(&schedule);
    let read = || list(&bearer(&at.vm, JOBS, &observer).send());
    machine.run(&["sign-out"]).expect_code(0);
    bearer(&at.vm, JOBS, &credential).send().expect_status(401);
    await_state(job, "blocked", read);
    assert!(observe(&db).is_empty());
    let path = format!("{JOBS}/{job}");
    post_as_tool(&at, &observer, &path, &json!({"action":"resume"})).expect_status(200);
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], ADA);
    post_as_tool(&at, &observer, &path, &json!({"action":"cancel"})).expect_status(200);
}

#[test]
fn browser_sign_out_ends_its_own_retries_but_not_the_tool_confirmed_in_that_browser() {
    let (at, db) = connected();
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    let challenge = Challenge::fresh();
    let port = blackbox::postgres::free_port().unwrap();
    let address = at.tool_address(&challenge.challenge, Some(port), "job-test");
    let steps = at.walk_tool_to_page(&mut browser, &address);
    let confirmed =
        at.answer_tool_page(&mut browser, steps.last().unwrap(), Decision::Confirm, None);
    let grant = at.grant_of(&confirmed, port);
    let signed_in = at.post_tool_sign_in(challenge.verifier(), Some(&grant));
    let body = signed_in.expect_status(201).json();
    let tool = body["credential"].as_str().unwrap();
    let schedule = post_as_tool(&at, tool, JOBS, &json!({"name":"digest","every_seconds":3}))
        .expect_status(201)
        .json();
    let accepted = at
        .get_json(&mut browser, APP, "/retry")
        .expect_status(200)
        .json();
    let first = attempts(&db, 1);
    assert_eq!(first[0]["name"], "retry");
    assert_identity(&first[0], ADA);
    at.sign_out(&mut browser).response.expect_status(200);
    at.provider.set_groups(ADA, &["audit"]);
    // Do not poll with the tool until the schedule has run. Its own
    // dispatch, not a list request, must renew the identity and Groups.
    let rows = attempts(&db, 2);
    assert_eq!(rows[1]["name"], "digest");
    assert_identity(&rows[1], ADA);
    assert_eq!(rows[1]["groups"], json!(["audit"]));
    assert!(!at.provider.grants("refresh_token").is_empty());
    let all = list(&bearer(&at.vm, JOBS, tool).send());
    let blocked = find(all.clone(), id(&accepted));
    assert_eq!(blocked["state"], "blocked");
    assert!(blocked["reason"].is_string());
    assert_eq!(find(all.clone(), id(&schedule))["user"], ADA);
    let mut sensitive = at.provider.issued();
    sensitive.push(tool.to_owned());
    at.assert_none_in_log(&sensitive, "background dispatch");
    let markers = sensitive
        .iter()
        .fold(Markers::default(), |m, value| m.and("authority", value));
    assert!(markers.found_in(&json!(all).to_string()).is_empty());
    assert!(
        Dump::of(at.vm.platform()).where_found(&markers).is_empty(),
        "platform database contains a credential or provider token"
    );
}

/// Read only scheduling facts. In particular, the sign-in table itself
/// may be unavailable, so do not depend on a working sign-in to check them.
fn occurrence(sql: &Sql) -> String {
    sql.value(
        "SELECT jsonb_build_array(next_at, scheduled_at, run_id, request, attempt)::text FROM jobs",
    )
    .expect("one Job")
}

fn assert_deferred(sql: &Sql, original: &str, expected_reason: &str) {
    let reason = wait::until("release and defer without starting", WITHIN, POLL, || {
        sql.value(
            "SELECT coalesce(reason, '') FROM jobs WHERE state='queued'
                   AND check_after > now() AND lease IS NULL AND lease_until IS NULL",
        )
    });
    assert_eq!(reason, expected_reason);
    assert_eq!(
        occurrence(sql),
        original,
        "a check spent or moved the attempt"
    );
}

fn hold_tool_credentials(holder: &Sql) {
    // A plain read still works. Only a reader requiring the live
    // credential's row lock before dispatch must wait.
    holder.batch("BEGIN; SELECT 1 FROM tool_credentials FOR UPDATE");
}

fn wait_for_row_lock(sql: &Sql, holder: &Sql) -> String {
    let pid = holder.value("SELECT pg_backend_pid()").unwrap();
    let blocked = format!(
        "SELECT pid::text FROM pg_stat_activity WHERE datname=current_database()
           AND {pid}=ANY(pg_blocking_pids(pid))"
    );
    wait::until("a reader waiting for a row lock", WITHIN, POLL, || {
        sql.value(&blocked)
    })
}

/// A real sign-in refresh writes a new membership list. Keep its change
/// invisible to ordinary reads until the live authorization check waits.
/// The newest tool credential belongs to the requesting User, leaving
/// Ada's independent management sign-in free for concurrent changes.
fn hold_latest_tool(holder: &Sql) {
    holder.batch("BEGIN; SET LOCAL lock_timeout='1s'");
    assert_eq!(
        holder
            .batch("SELECT 1 FROM tool_credentials ORDER BY made DESC LIMIT 1 FOR UPDATE")
            .len(),
        1
    );
}

fn commit_tool_renewal(at: &Installation, holder: &Sql, user: &str) {
    at.provider.set_groups(user, &["audit"]);
    let changed = holder.batch(&format!(
        "UPDATE tool_credentials SET groups=ARRAY['audit'], renewed_at=clock_timestamp()
         WHERE digest=(SELECT digest FROM tool_credentials ORDER BY made DESC LIMIT 1)
           AND user_id='{user}' RETURNING 1"
    ));
    assert_eq!(changed.len(), 1);
    holder.batch("COMMIT");
}

fn schedule_digest(at: &Installation, tool: &str) -> Value {
    post_as_tool(
        at,
        tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201)
    .json()
}

#[test]
fn a_tool_schedule_uses_the_renewed_groups_when_its_final_check_waited() {
    let (at, db) = shared_jobs();
    let tool = at.tool_credential_for(ADA);
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    schedule_digest(&at, &tool);
    hold_latest_tool(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    wait_for_row_lock(&sql, &holder);
    assert!(observe(&db).is_empty());
    assert!(
        sql.value("SELECT 1 FROM jobs WHERE attempt IS NULL AND request IS NULL")
            .is_some()
    );
    commit_tool_renewal(&at, &holder, ADA);

    let rows = attempts(&db, 1);
    assert_identity(&rows[0], ADA);
    assert_eq!(rows[0]["attempt"], 1);
    assert_eq!(rows[0]["groups"], json!(["audit"]));
}

#[test]
fn a_browser_retry_uses_the_renewed_groups_when_its_final_check_waited() {
    let (at, db) = shared_jobs();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    at.get_json(&mut browser, APP, "/retry").expect_status(200);
    let first = attempts(&db, 1);
    assert_eq!(first[0]["groups"], json!(["finance"]));
    wait::until("failed first attempt", WITHIN, POLL, || {
        sql.value("SELECT 1 FROM jobs WHERE state='queued' AND attempt=1 AND retry")
    });
    holder.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM sessions WHERE id=(SELECT session_id FROM jobs) FOR UPDATE");
    sql.batch("UPDATE jobs SET next_at=now()");
    let before = occurrence(&sql);
    wait_for_row_lock(&sql, &holder);
    assert_eq!(observe(&db), first);
    assert_eq!(occurrence(&sql), before);
    at.provider.set_groups(ADA, &["audit"]);
    assert_eq!(
        holder
            .batch(
                "UPDATE sessions SET groups=ARRAY['audit'], renewed_at=clock_timestamp()
         WHERE id=(SELECT session_id FROM jobs) RETURNING 1"
            )
            .len(),
        1
    );
    holder.batch("COMMIT");

    let rows = attempts(&db, 2);
    assert_identity(&rows[1], ADA);
    assert_eq!(rows[1]["id"], first[0]["id"]);
    assert_eq!(rows[1]["scheduledAt"], first[0]["scheduledAt"]);
    assert_eq!(rows[1]["attempt"], 2);
    assert_eq!(rows[1]["groups"], json!(["audit"]));
}

#[derive(Clone, Copy)]
enum ChangeAtStart {
    MembershipLost,
    SharingRemoved,
    DeclarationRemoved,
    VersionReplaced,
}

#[test]
fn a_group_loss_during_the_final_check_cannot_start_a_job() {
    change_during_start(ChangeAtStart::MembershipLost);
}

#[test]
fn a_share_removed_during_the_final_check_cannot_start_a_job() {
    change_during_start(ChangeAtStart::SharingRemoved);
}

#[test]
fn a_declaration_removed_during_the_final_check_cannot_start_a_job() {
    change_during_start(ChangeAtStart::DeclarationRemoved);
}

#[test]
fn a_replacement_version_still_declaring_the_job_runs_the_unspent_attempt() {
    change_during_start(ChangeAtStart::VersionReplaced);
}

fn change_during_start(change: ChangeAtStart) {
    let (at, db) = shared_jobs();
    let owner = at.tool_credential_for(ADA);
    let tool = at.tool_credential_for(GRACE);
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    schedule_digest(&at, &tool);
    // Prepare and publish any replacement Version's source before holding
    // the tool row: the change under test is the Version write itself.
    let replacement = match change {
        ChangeAtStart::DeclarationRemoved => {
            let mut version = version_body_of(fixture());
            version["declared_access"]["jobs"] = json!(["retry"]);
            Some(blackbox::source::verified_version_body_bearer(
                &at.vm, &owner, APP, &version,
            ))
        }
        ChangeAtStart::VersionReplaced => Some(blackbox::source::verified_version_body_bearer(
            &at.vm,
            &owner,
            APP,
            &version_body_of(fixture()),
        )),
        _ => None,
    };
    hold_latest_tool(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    wait_for_row_lock(&sql, &holder);
    assert!(observe(&db).is_empty());
    let update = |action: &str, body: &Value, status| {
        bearer(&at.vm, &format!("/v1/applications/{APP}/{action}"), &owner)
            .method("POST")
            .json(body)
            .timeout(Duration::from_secs(3))
            .send()
            .expect_status(status);
        holder.batch("ROLLBACK");
    };
    match change {
        ChangeAtStart::MembershipLost => commit_tool_renewal(&at, &holder, GRACE),
        ChangeAtStart::SharingRemoved => update("sharing", &remove(&[group("devops")]), 200),
        ChangeAtStart::DeclarationRemoved => {
            update("versions", replacement.as_ref().unwrap(), 201);
        }
        ChangeAtStart::VersionReplaced => {
            update("versions", replacement.as_ref().unwrap(), 201);
            let rows = attempts(&db, 1);
            assert_identity(&rows[0], GRACE);
            assert_eq!(rows[0]["attempt"], 1);
            let request = rows[0]["identity"]["request"].as_str().unwrap();
            assert_eq!(at.vm.records_of_id(request).request["version"], 2);
            return;
        }
    }
    assert_blocked_before_start(&sql, &db);
}

fn assert_blocked_before_start(sql: &Sql, db: &OwnDatabase) {
    let state = wait::until(
        "lost authorization or unexpected start",
        WITHIN,
        POLL,
        // A disable can block the Job before the worker releases its place.
        || {
            sql.value("SELECT state FROM jobs WHERE (state='blocked' AND lease IS NULL) OR attempt IS NOT NULL")
        },
    );
    assert_eq!(state, "blocked");
    assert!(
        sql.value("SELECT 1 FROM jobs WHERE attempt IS NULL AND request IS NULL AND lease IS NULL")
            .is_some()
    );
    assert!(observe(db).is_empty());
}

fn disable_then_enable(at: &Installation, admin_tool: &str) {
    for action in ["disable", "enable"] {
        bearer(
            &at.vm,
            &format!("/v1/applications/{APP}/{action}"),
            admin_tool,
        )
        .method("POST")
        .json(&json!({}))
        .timeout(Duration::from_secs(2))
        .send()
        .expect_status(200);
    }
}

#[test]
fn disable_then_enable_cannot_restore_a_waiting_dispatch() {
    let at = administered(&[]);
    let admin_tool = at.tool_credential_for(ADA);
    let db = install_jobs(&at, &admin_tool);
    let tool = at.tool_credential_for(ADA);
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let schedule = schedule_digest(&at, &tool);
    hold_latest_tool(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    wait_for_row_lock(&sql, &holder);
    disable_then_enable(&at, &admin_tool);
    holder.batch("ROLLBACK");
    assert_blocked_before_start(&sql, &db);

    // Only a fresh request from the owner should allow the first tick.
    let path = format!("{JOBS}/{}", id(&schedule));
    post_as_tool(&at, &tool, &path, &json!({"action":"resume"})).expect_status(200);
    sql.batch("UPDATE jobs SET next_at=now()");
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], ADA);
    assert_eq!(rows[0]["attempt"], 1);
}

#[test]
fn disable_then_enable_cannot_restore_a_waiting_browser_enqueue() {
    let at = administered(&[]);
    let admin_tool = at.tool_credential_for(ADA);
    let db = install_jobs(&at, &admin_tool);
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    holder.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM sessions FOR UPDATE");
    let (response, waiter) = std::thread::scope(|scope| {
        let request = scope.spawn(|| at.get_json(&mut browser, APP, "/enqueue"));
        let waiter = wait_for_row_lock(&sql, &holder);
        disable_then_enable(&at, &admin_tool);
        holder.batch("ROLLBACK");
        (request.join().unwrap(), waiter)
    });
    // Disable can answer the request before the transaction finishes.
    let settled = format!(
        "SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM pg_stat_activity
          WHERE pid={waiter} AND xact_start IS NOT NULL)"
    );
    wait::until(
        "the stopped enqueue transaction to end",
        WITHIN,
        POLL,
        || sql.value(&settled),
    );
    assert!(sql.value("SELECT 1 FROM jobs").is_none());
    assert!(observe(&db).is_empty());
    assert_ne!(response.status, 200);
}

#[test]
fn a_group_loss_during_browser_enqueue_cannot_create_work() {
    let (at, db) = shared_jobs();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let mut browser = at.browser_as(GRACE);
    at.sign_in(&mut browser, APP, "/");
    holder.batch(&format!(
        "BEGIN; SET LOCAL lock_timeout='1s';
        SELECT 1 FROM sessions WHERE user_id='{GRACE}' FOR UPDATE"
    ));
    let response = std::thread::scope(|scope| {
        let request = scope.spawn(|| at.get_json(&mut browser, APP, "/enqueue"));
        wait_for_row_lock(&sql, &holder);
        at.provider.set_groups(GRACE, &["audit"]);
        let changed = holder.batch(&format!(
            "UPDATE sessions SET groups=ARRAY['audit'], renewed_at=clock_timestamp()
             WHERE user_id='{GRACE}' RETURNING 1"
        ));
        assert_eq!(changed.len(), 1);
        holder.batch("COMMIT");
        request.join().unwrap()
    });
    assert!((400..500).contains(&response.status), "{}", response.status);
    assert!(sql.value("SELECT 1 FROM jobs").is_none());
    assert!(observe(&db).is_empty());
}

fn post_during_renewal(at: &Installation, user: &str, target: &str, body: &Value) -> Response {
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(user);
    hold_latest_tool(&holder);
    std::thread::scope(|scope| {
        let request = scope.spawn(|| post_as_tool(at, &tool, target, body));
        wait_for_row_lock(&sql, &holder);
        commit_tool_renewal(at, &holder, user);
        request.join().unwrap()
    })
}

#[test]
fn a_group_loss_during_submit_cannot_create_work() {
    let (at, db) = shared_jobs();
    let sql = admin::platform_sql(&at.vm);
    let schedule = json!({"name":"digest","every_seconds":3600});
    let response = post_during_renewal(&at, GRACE, JOBS, &schedule);
    assert_api_error(&response, 404, "not-found");
    assert!(sql.value("SELECT 1 FROM jobs").is_none());
    assert!(observe(&db).is_empty());
}

#[test]
fn a_group_loss_during_resume_cannot_replace_the_binding() {
    let (at, db) = shared_jobs();
    let sql = admin::platform_sql(&at.vm);
    let original = at.tool_credential_for(GRACE);
    let job = schedule_digest(&at, &original);
    let path = format!("{JOBS}/{}", id(&job));
    post_as_tool(&at, &original, &path, &json!({"action":"pause"})).expect_status(200);
    sql.batch("CREATE TEMP TABLE paused AS SELECT revision, tool_digest FROM jobs");
    let response = post_during_renewal(&at, GRACE, &path, &json!({"action":"resume"}));
    assert_api_error(&response, 404, "not-found");
    assert!(
        sql.value(
            "SELECT 1 FROM jobs j, paused p WHERE j.state='paused' AND j.revision=p.revision
                AND j.tool_digest IS NOT DISTINCT FROM p.tool_digest"
        )
        .is_some()
    );
    assert!(observe(&db).is_empty());
}

#[test]
fn a_group_change_during_submit_and_resume_preserves_the_owners_access() {
    let (at, db) = shared_jobs();
    let sql = admin::platform_sql(&at.vm);
    let schedule = json!({"name":"digest","every_seconds":3600});
    let job = post_during_renewal(&at, ADA, JOBS, &schedule)
        .expect_status(201)
        .json();
    assert_eq!(job["user"], ADA);
    let path = format!("{JOBS}/{}", id(&job));
    let tool = at.tool_credential_for(ADA);
    post_as_tool(&at, &tool, &path, &json!({"action":"pause"})).expect_status(200);

    // The next sign-in also changes from finance to audit while waiting.
    at.provider.set_groups(ADA, &["finance"]);
    let resumed = post_during_renewal(&at, ADA, &path, &json!({"action":"resume"}))
        .expect_status(200)
        .json();
    assert_eq!(id(&resumed), id(&job));
    assert_eq!(resumed["state"], "queued");
    assert!(
        sql.value(
            "SELECT 1 FROM jobs WHERE tool_digest=(
        SELECT digest FROM tool_credentials ORDER BY made DESC LIMIT 1)"
        )
        .is_some()
    );
    sql.batch("UPDATE jobs SET next_at=now()");
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], ADA);
    assert_eq!(rows[0]["groups"], json!(["audit"]));
    assert_eq!(rows[0]["attempt"], 1);
}

// Use the database clock and an independent copy of the deadline. A
// cleanup query may remove an expired session as soon as its lock drops.
fn expiring_sign_in(sql: &Sql, update: &str) {
    sql.batch(
        "CREATE TEMP TABLE expiry AS SELECT clock_timestamp()+interval '2 seconds' AS deadline",
    );
    assert!(!sql.batch(update).is_empty());
}

fn expiring_tools(sql: &Sql) {
    expiring_sign_in(
        sql,
        "UPDATE tool_credentials SET expires_at=(SELECT deadline FROM expiry) RETURNING 1",
    );
}

fn release_after_sign_in_ends(sql: &Sql, holder: &Sql) {
    wait_for_row_lock(sql, holder);
    assert!(
        sql.value("SELECT 1 FROM expiry WHERE deadline>clock_timestamp()")
            .is_some(),
        "the reader must be waiting before its sign-in expires"
    );
    wait::until("sign-in expiry", Duration::from_secs(3), POLL, || {
        sql.value("SELECT 1 FROM expiry WHERE deadline<=clock_timestamp()")
    });
    holder.batch("ROLLBACK");
}

fn assert_sign_in_ended(sql: &Sql, db: &OwnDatabase, before: &[Value]) {
    let settled = wait::until(
        "sign-in decision or unexpected dispatch",
        WITHIN,
        POLL,
        || {
            sql.value(
                "SELECT state FROM jobs WHERE state='blocked' OR attempt IS NOT NULL AND NOT retry",
            )
        },
    );
    assert_eq!(settled, "blocked");
    assert_eq!(
        sql.value("SELECT reason FROM jobs WHERE lease IS NULL AND lease_until IS NULL")
            .as_deref(),
        Some("sign-in-ended")
    );
    assert_eq!(observe(db), before);
}

#[derive(Clone, Copy)]
enum StartLock {
    Tool,
    Job,
}

#[test]
fn a_tool_credential_expiring_during_the_final_check_blocks_dispatch() {
    tool_expiring_at_start(StartLock::Tool);
}

#[test]
fn a_tool_credential_expiring_while_waiting_for_the_job_blocks_dispatch() {
    tool_expiring_at_start(StartLock::Job);
}

fn tool_expiring_at_start(blocked_at: StartLock) {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let row = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(ADA);
    post_as_tool(
        &at,
        &tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201);
    expiring_tools(&sql);
    hold_tool_credentials(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    match blocked_at {
        StartLock::Tool => release_after_sign_in_ends(&sql, &holder),
        StartLock::Job => {
            wait_for_row_lock(&sql, &holder);
            row.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM jobs FOR UPDATE");
            holder.batch("ROLLBACK");
            release_after_sign_in_ends(&sql, &row);
        }
    }
    assert_sign_in_ended(&sql, &db, &[]);
    assert!(
        sql.value("SELECT 1 FROM jobs WHERE attempt IS NULL AND request IS NULL")
            .is_some()
    );
}

#[test]
fn a_browser_session_expiring_during_the_final_check_blocks_the_retry() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    at.get_json(&mut browser, APP, "/retry").expect_status(200);
    let first = attempts(&db, 1);
    wait::until("failed first attempt", WITHIN, POLL, || {
        sql.value("SELECT 1 FROM jobs WHERE state='queued' AND attempt=1 AND retry")
    });
    expiring_sign_in(
        &sql,
        "UPDATE sessions SET ends_at=(SELECT deadline FROM expiry) RETURNING 1",
    );
    holder.batch("BEGIN; SELECT 1 FROM sessions FOR UPDATE");
    sql.batch("UPDATE jobs SET next_at=now()");
    release_after_sign_in_ends(&sql, &holder);
    assert_sign_in_ended(&sql, &db, &first);
    assert_eq!(sql.value("SELECT attempt FROM jobs").as_deref(), Some("1"));
}

#[test]
fn submitting_while_the_tool_sign_in_expires_cannot_create_work() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(ADA);
    expiring_tools(&sql);
    hold_tool_credentials(&holder);
    let response = std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            post_as_tool(
                &at,
                &tool,
                JOBS,
                &json!({"name":"digest","every_seconds":3600}),
            )
        });
        release_after_sign_in_ends(&sql, &holder);
        request.join().unwrap()
    });
    assert!((400..500).contains(&response.status), "{}", response.status);
    assert!(sql.value("SELECT 1 FROM jobs").is_none());
    assert!(observe(&db).is_empty());
}

#[test]
fn resuming_while_the_tool_sign_in_expires_cannot_replace_the_binding() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let original = at.tool_credential_for(ADA);
    let job = post_as_tool(
        &at,
        &original,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201)
    .json();
    let path = format!("{JOBS}/{}", id(&job));
    post_as_tool(&at, &original, &path, &json!({"action":"pause"})).expect_status(200);
    let tool = at.tool_credential_for(ADA);
    sql.batch("CREATE TEMP TABLE paused AS SELECT revision, tool_digest FROM jobs");
    expiring_tools(&sql);
    holder.batch("BEGIN; SELECT 1 FROM jobs FOR UPDATE");
    let response = std::thread::scope(|scope| {
        let request = scope.spawn(|| post_as_tool(&at, &tool, &path, &json!({"action":"resume"})));
        release_after_sign_in_ends(&sql, &holder);
        request.join().unwrap()
    });
    assert!((400..500).contains(&response.status), "{}", response.status);
    assert!(
        sql.value(
            "SELECT 1 FROM jobs j, paused p WHERE j.state='paused' AND j.revision=p.revision
                      AND j.tool_digest IS NOT DISTINCT FROM p.tool_digest"
        )
        .is_some()
    );
    assert!(observe(&db).is_empty());
}

fn release_after_expiry(sql: &Sql, row: &Sql) {
    wait_for_row_lock(sql, row);
    assert!(
        sql.value("SELECT 1 FROM jobs WHERE lease_until>clock_timestamp()")
            .is_some()
    );
    wait::until("lease deadline", Duration::from_secs(4), POLL, || {
        sql.value("SELECT 1 FROM jobs WHERE lease_until<=clock_timestamp()")
    });
    row.batch("ROLLBACK");
}

#[test]
fn a_reservation_expired_during_settlement_cannot_commit_the_success() {
    let (vm, db) = installed();
    let sql = admin::platform_sql(&vm);
    let row = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    let job = submit(&api, &json!({"name":"slow"}));
    let first = attempts(&db, 1);
    sql.batch("UPDATE jobs SET lease_until=clock_timestamp()+interval '4 seconds'");
    row.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM jobs FOR UPDATE");
    vm.wait_for_record("worker finished before lease expired", |r| {
        r["event"] == "request" && r["request"] == first[0]["identity"]["request"]
    });
    release_after_expiry(&sql, &row);
    assert_retried_once(&api, &job, &db);
}

#[test]
fn a_heartbeat_cannot_revive_a_lease_expired_while_waiting_for_the_row() {
    let (vm, db) = installed();
    let sql = admin::platform_sql(&vm);
    let row = admin::platform_sql(&vm);
    let api = vm.api_as(&alice());
    let job = submit(
        &api,
        &json!({"name":"slow","payload_json":json!({"key":"hold-heartbeat"}).to_string()}),
    );
    attempts(&db, 1);
    // The handler holds the first attempt for eight seconds. Let the
    // five-second heartbeat wait for the row until after its lease ends.
    sql.batch(
        "CREATE TABLE renewed (lease text);
         CREATE FUNCTION record_renewal() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN INSERT INTO renewed VALUES (NEW.lease); RETURN NEW; END $$;
         CREATE TRIGGER record_renewal AFTER UPDATE ON jobs FOR EACH ROW
           WHEN (OLD.lease=NEW.lease AND OLD.lease_until<NEW.lease_until)
           EXECUTE FUNCTION record_renewal();
         UPDATE jobs SET lease_until=clock_timestamp()+interval '6 seconds'",
    );
    row.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM jobs FOR UPDATE");
    release_after_expiry(&sql, &row);
    assert!(observe(&db)[0]["end"].is_null());
    state(&api, id(&job), "succeeded");
    assert!(
        sql.value("SELECT 1 FROM renewed").is_none(),
        "an expired lease was renewed"
    );
    assert_retried_once(&api, &job, &db);
}

fn assert_retried_once(api: &Api<'_>, job: &Value, db: &OwnDatabase) {
    let done = state(api, id(job), "succeeded");
    assert_eq!(done["last_run"]["attempt"], 2);
    let rows = observe(db);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["id"], rows[0]["id"]);
    assert_eq!(rows[1]["scheduledAt"], rows[0]["scheduledAt"]);
    assert_eq!(rows[1]["attempt"], 2);
}

#[test]
fn a_reservation_expired_during_the_final_check_cannot_start_an_attempt() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(ADA);
    post_as_tool(
        &at,
        &tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201);
    // Record the lease *at the write*. A valid replacement can run soon
    // after expiry, so merely counting Application effects misses this race.
    sql.batch(
        "CREATE TABLE started_by (lease text);
               CREATE FUNCTION record_start() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN INSERT INTO started_by VALUES (NEW.lease); RETURN NEW; END $$;
               CREATE TRIGGER record_start AFTER UPDATE ON jobs FOR EACH ROW
                 WHEN (OLD.state='queued' AND NEW.state='running') EXECUTE FUNCTION record_start()",
    );
    hold_tool_credentials(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    wait_for_row_lock(&sql, &holder);
    let row = admin::platform_sql(&at.vm);
    let expired = sql
        .value(
            "UPDATE jobs SET lease_until=clock_timestamp()+interval '2 seconds'
         WHERE state='queued' RETURNING lease",
        )
        .expect("a reservation during authorization");
    // Block the start itself without changing the row. An UPDATE can
    // evaluate its condition before waiting for this lock.
    row.batch("BEGIN; SET LOCAL lock_timeout='1s'; SELECT 1 FROM jobs FOR UPDATE");
    holder.batch("ROLLBACK");
    release_after_expiry(&sql, &row);
    let rows = attempts(&db, 1);
    assert_eq!(rows[0]["attempt"], 1);
    let started = sql.value("SELECT lease FROM started_by").unwrap();
    assert_ne!(expired, started, "the expired worker dispatched");
}

#[test]
fn pausing_while_the_final_authorization_check_waits_refuses_the_stale_start() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(ADA);
    let schedule = post_as_tool(
        &at,
        &tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201)
    .json();
    hold_tool_credentials(&holder);
    sql.batch("UPDATE jobs SET next_at=now()");
    wait_for_row_lock(&sql, &holder);
    // Make the same decision as pause through a separate connection. This
    // avoids waiting on the very tool sign-in held for the dispatch check.
    let paused = sql.batch(
        "SET lock_timeout='1s';
         UPDATE jobs SET state='paused', next_at=NULL, revision=revision+1
          WHERE state='queued' AND lease IS NOT NULL AND attempt IS NULL RETURNING 1",
    );
    holder.batch("ROLLBACK");
    assert_eq!(paused.len(), 1);
    let record = at.assert_logged(
        "request",
        &[("method", json!("POST")), ("path", json!("/"))],
    );
    wait::until("release of the obsolete reservation", WITHIN, POLL, || {
        sql.value("SELECT 1 FROM jobs WHERE lease IS NULL AND lease_until IS NULL")
    });
    // The original credential still works after the refused dispatch.
    let current = find(list(&bearer(&at.vm, JOBS, &tool).send()), id(&schedule));
    assert_eq!(current["state"], "paused");
    for field in ["next_at", "last_run", "reason"] {
        assert_eq!(current.get(field), Some(&Value::Null), "{current}");
    }
    assert!(observe(&db).is_empty());
    assert_eq!(record["status"], 401, "{record}");
}

#[derive(Clone, Copy)]
enum ToolOutage {
    Lookup,
    FinalCheck,
    Provider,
}

#[test]
fn an_unreadable_tool_authorization_defers_the_job() {
    check_tool_recovery(ToolOutage::Lookup);
}

#[test]
fn a_timeout_checking_the_live_tool_authorization_at_start_defers_the_job() {
    check_tool_recovery(ToolOutage::FinalCheck);
}

#[test]
fn renewal_after_a_provider_outage_uses_current_groups_without_spending_an_attempt() {
    check_tool_recovery(ToolOutage::Provider);
}

fn check_tool_recovery(fault: ToolOutage) {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let holder = admin::platform_sql(&at.vm);
    let tool = at.tool_credential_for(ADA);
    let began = Instant::now();
    let schedule = post_as_tool(
        &at,
        &tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3600}),
    )
    .expect_status(201)
    .json();
    at.provider.set_groups(ADA, &["audit"]);
    match fault {
        ToolOutage::Lookup => {
            sql.batch("ALTER TABLE tool_credentials RENAME TO unavailable_credentials");
        }
        ToolOutage::FinalCheck => {
            hold_tool_credentials(&holder);
        }
        ToolOutage::Provider => {
            wait_past(began, Duration::from_secs(2));
            at.provider.set_outage(Outage::Close);
        }
    }
    // First tick now, subsequent ticks an hour apart even while red.
    sql.batch("UPDATE jobs SET next_at=now()");
    let original = occurrence(&sql);
    if matches!(fault, ToolOutage::FinalCheck) {
        wait_for_row_lock(&sql, &holder);
    }
    if matches!(fault, ToolOutage::Provider) {
        at.assert_logged("identity-provider-unanswered", &[("call", json!("token"))]);
    }
    assert_deferred(&sql, &original, "authorization-unavailable");
    assert!(observe(&db).is_empty(), "ran on stale Groups");
    // Let renewal become due before restoring the original authorization.
    if matches!(fault, ToolOutage::Lookup) {
        wait_past(began, Duration::from_secs(2));
    }
    match fault {
        ToolOutage::Lookup => {
            sql.batch("ALTER TABLE unavailable_credentials RENAME TO tool_credentials");
        }
        ToolOutage::FinalCheck => {
            holder.batch("ROLLBACK");
        }
        ToolOutage::Provider => at.provider.set_outage(Outage::None),
    }
    // No intervening tool request can renew the scheduler's sign-in.
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], ADA);
    assert_eq!(rows[0]["groups"], json!(["audit"]));
    assert_eq!(rows[0]["attempt"], 1);
    let read = || list(&bearer(&at.vm, JOBS, &tool).send());
    let recovered = wait::until("next recurring occurrence", WITHIN, POLL, || {
        let job = find(read(), id(&schedule));
        (job["last_run"]["state"] == "succeeded").then_some(job)
    });
    assert_eq!(recovered["state"], "queued");
    assert_eq!(recovered.get("reason"), Some(&Value::Null));
    assert_eq!(
        recovered["last_run"]["request"],
        rows[0]["identity"]["request"]
    );
    at.assert_none_in_log(&[tool], "Job authorization");
}

#[test]
fn an_unreadable_browser_session_defers_a_retry_and_preserves_the_first_attempt() {
    let (at, db) = connected();
    let sql = admin::platform_sql(&at.vm);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    let began = Instant::now();
    at.get_json(&mut browser, APP, "/retry").expect_status(200);
    let first = attempts(&db, 1);
    assert_identity(&first[0], ADA);
    assert_eq!(first[0]["groups"], json!(["finance"]));
    wait::until("first failure", WITHIN, POLL, || {
        sql.value("SELECT 1 FROM jobs WHERE retry AND attempt=1 AND state='queued'")
    });
    let original = occurrence(&sql);
    sql.batch("ALTER TABLE sessions RENAME TO unavailable_sessions");
    at.provider.set_groups(ADA, &["audit"]);
    assert_deferred(&sql, &original, "authorization-unavailable");
    wait_past(began, Duration::from_secs(2));
    assert_eq!(observe(&db), first, "retried with no session");
    sql.batch("ALTER TABLE unavailable_sessions RENAME TO sessions");
    let rows = attempts(&db, 2);
    assert_identity(&rows[1], ADA);
    assert_eq!(rows[1]["groups"], json!(["audit"]));
    assert_eq!(rows[1]["attempt"], 2);
    assert_eq!(rows[1]["id"], first[0]["id"]);
    assert_eq!(rows[1]["scheduledAt"], first[0]["scheduledAt"]);
    assert_ne!(
        rows[1]["identity"]["request"],
        first[0]["identity"]["request"]
    );
}

#[test]
fn an_uncommitted_start_is_not_a_failure_of_the_users_authorization() {
    let (vm, db) = installed();
    let api = vm.api_as(&alice());
    let sql = admin::platform_sql(&vm);
    // A sequence records the failed start even when its transaction rolls
    // back. The queue remains writable for the release and next check.
    sql.batch(
        "CREATE SEQUENCE start_seen;
               CREATE FUNCTION refuse_start() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN
                   PERFORM nextval('start_seen');
                   RAISE EXCEPTION 'start-fault-marker';
                 END $$;
               CREATE TRIGGER refuse_start BEFORE UPDATE ON jobs FOR EACH ROW
                 WHEN (NEW.state='running') EXECUTE FUNCTION refuse_start()",
    );
    let job = submit(&api, &json!({"name":"digest"}));
    let original = occurrence(&sql);
    wait::until("attempt to persist start", WITHIN, POLL, || {
        sql.value("SELECT 1 FROM start_seen WHERE is_called")
    });
    assert_deferred(&sql, &original, "");
    let pending = find(jobs(&api), id(&job));
    assert_eq!(pending.get("last_run"), Some(&Value::Null));
    assert_eq!(pending.get("reason"), Some(&Value::Null));
    assert_eq!(pending["next_at"], job["next_at"]);
    assert!(!pending.to_string().contains("start-fault-marker"));
    assert!(observe(&db).is_empty());
    sql.batch("DROP TRIGGER refuse_start ON jobs");
    let recovered = state(&api, id(&job), "succeeded");
    let rows = attempts(&db, 1);
    assert_identity(&rows[0], &alice().id);
    assert_eq!(rows[0]["attempt"], 1);
    assert_eq!(
        rows[0]["identity"]["request"],
        recovered["last_run"]["request"]
    );
}

#[test]
fn the_provider_must_answer_renewal_before_a_scheduled_dispatch() {
    let (at, db) = connected();
    let tool = at.tool_credential_for(ADA);
    let schedule = post_as_tool(
        &at,
        &tool,
        JOBS,
        &json!({"name":"digest","every_seconds":3}),
    )
    .expect_status(201)
    .json();
    at.provider.set_outage(Outage::Close);
    at.assert_logged("identity-provider-unanswered", &[("call", json!("token"))]);
    assert!(observe(&db).is_empty(), "ran on stale Groups");
    at.provider.set_outage(Outage::None);
    // The failed credential is itself in backoff. Read with another login
    // of the same User before the scheduler's next authorization check.
    let observer = at.tool_credential_for(ADA);
    let job = find(list(&bearer(&at.vm, JOBS, &observer).send()), id(&schedule));
    assert_eq!(job["state"], "queued", "{job}");
    assert_eq!(job["reason"], "authorization-unavailable", "{job}");
    assert!(job["next_at"].is_string());
    at.provider.disable(ADA);
    wait_past(Instant::now(), Duration::from_secs(3));
    assert!(observe(&db).is_empty(), "ran after the User was disabled");
}

#[test]
fn a_stand_in_schedule_cannot_survive_a_switch_to_oidc_as_a_trusted_user() {
    let options = oidc_options();
    let vm = Vm::start(&options.clone().stand_in_sign_in());
    let db = sdk::install(&vm, fixture());
    submit(
        &vm.api_as(&bob()),
        &json!({"name":"digest","every_seconds":2}),
    );
    let options = options.platform(vm.platform());
    drop(vm);
    let at = Installation::from(Provider::start(&[ada()]), &options);
    wait_past(Instant::now(), Duration::from_secs(3));
    assert!(observe(&db).is_empty());
    assert!(list(&bearer(&at.vm, JOBS, &at.tool_credential_for(ADA)).send()).is_empty());
}
