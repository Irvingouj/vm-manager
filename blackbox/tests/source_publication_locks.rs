//! The fixture source publication lock: one fixed stripe per hosted repository
//! (Application name and immutable id on the platform), so different commits
//! and Users of one repository serialize on the expected push tip while
//! unrelated repositories can publish concurrently, and concurrent callers
//! for the same receipt reuse the cached publication.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use blackbox::http::Response;
use blackbox::people::{alice, dana};
use blackbox::postgres::Platform;
use blackbox::source::{PublishedSource, commit_of, publish_with};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);
const LOCK_GRACE: Duration = Duration::from_millis(400);

struct SerializedPublication {
    first: std::thread::Result<PublishedSource>,
    second: std::thread::Result<PublishedSource>,
    early: bool,
}

struct StripePublicationPair {
    first: std::thread::Result<PublishedSource>,
    second: std::thread::Result<PublishedSource>,
}

struct FakeRepository {
    application_id: i64,
    tip: Option<String>,
    published: Vec<String>,
    pushes_reads: usize,
}

impl FakeRepository {
    fn new(application_id: i64) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            application_id,
            tip: None,
            published: Vec::new(),
            pushes_reads: 0,
        }))
    }
}

fn fake_answer(status: u16, body: &Value) -> Response {
    let body = body.to_string();
    Response::parse_for_tests(&format!(
        "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ))
}

fn fake_get(state: &Arc<Mutex<FakeRepository>>, application: &str, target: &str) -> Response {
    if target == format!("/v1/applications/{application}") {
        let application_id = state.lock().unwrap().application_id;
        fake_answer(200, &json!({ "application_id": application_id }))
    } else if target == format!("/v1/applications/{application}/pushes") {
        let mut repository = state.lock().unwrap();
        repository.pushes_reads += 1;
        let pushes: Vec<Value> = repository
            .tip
            .iter()
            .map(|commit| json!({ "git_commit": commit }))
            .collect();
        fake_answer(200, &json!({ "pushes": pushes }))
    } else {
        panic!("unexpected GET {target}")
    }
}

fn fake_post(
    state: &Arc<Mutex<FakeRepository>>,
    application: &str,
    target: &str,
    body: &Value,
) -> Response {
    assert_eq!(target, format!("/v1/applications/{application}/source"));
    let mut repository = state.lock().unwrap();
    let tip = repository
        .tip
        .as_ref()
        .map(|commit| json!(commit))
        .unwrap_or(Value::Null);
    if body["expected"] != tip {
        return fake_answer(
            409,
            &json!({ "error": { "reason": "stale-tip", "message": "the expected tip is stale" } }),
        );
    }
    let commit = body["git_commit"]
        .as_str()
        .expect("fixture publication carries a string commit")
        .to_owned();
    repository.tip = Some(commit.clone());
    repository.published.push(commit.clone());
    let receipt = format!("receipt-{}-{commit}", repository.published.len());
    fake_answer(
        201,
        &json!({
            "application_id": repository.application_id,
            "git_commit": commit,
            "receipt": receipt,
        }),
    )
}

#[test]
fn different_commits_and_users_of_one_repository_serialize_and_use_the_latest_tip() {
    let platform = Platform::fresh();
    let application = "lock-board";
    let state = FakeRepository::new(7);
    let first_commit = commit_of(1);
    let second_commit = commit_of(2);
    let (first_post_tx, first_post_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (second_application_read_tx, second_application_read_rx) = sync_channel(1);
    let (second_early_post_tx, second_early_post_rx) = sync_channel(1);
    let released = Arc::new(AtomicBool::new(false));
    let shared_platform = &platform;

    let SerializedPublication {
        first,
        second,
        early,
    } = thread::scope(|scope| {
        let first_state = Arc::clone(&state);
        let first_user = dana().id;
        let first_commit_for_thread = first_commit.clone();
        let first = scope.spawn(move || {
            let get_state = Arc::clone(&first_state);
            let post_state = Arc::clone(&first_state);
            publish_with(
                shared_platform,
                &first_user,
                |target| fake_get(&get_state, application, target),
                |target, body| {
                    first_post_tx
                        .send(())
                        .expect("signal the first source POST");
                    release_rx
                        .recv_timeout(WAIT)
                        .expect("release the first source POST");
                    fake_post(&post_state, application, target, body)
                },
                application,
                &first_commit_for_thread,
            )
        });
        first_post_rx
            .recv_timeout(WAIT)
            .expect("the first publication reached POST source");

        let second_state = Arc::clone(&state);
        let second_user = alice().id;
        let released_second = Arc::clone(&released);
        let second_commit_for_thread = second_commit.clone();
        let second = scope.spawn(move || {
            let get_state = Arc::clone(&second_state);
            let post_state = Arc::clone(&second_state);
            publish_with(
                shared_platform,
                &second_user,
                |target| {
                    let response = fake_get(&get_state, application, target);
                    if target == format!("/v1/applications/{application}") {
                        second_application_read_tx
                            .send(())
                            .expect("signal the second Application read");
                    }
                    response
                },
                |target, body| {
                    if !released_second.load(Ordering::SeqCst) {
                        second_early_post_tx
                            .send(())
                            .expect("signal an early second source POST");
                        return fake_answer(409, &json!({ "error": { "reason": "stale-tip" } }));
                    }
                    fake_post(&post_state, application, target, body)
                },
                application,
                &second_commit_for_thread,
            )
        });
        second_application_read_rx
            .recv_timeout(WAIT)
            .expect("the second publication read its Application");
        let early = second_early_post_rx.recv_timeout(LOCK_GRACE).is_ok();
        released.store(true, Ordering::SeqCst);
        release_tx.send(()).expect("release the first source POST");
        SerializedPublication {
            first: first.join(),
            second: second.join(),
            early,
        }
    });
    assert!(
        !early,
        "the second publication posted source while the first held the repository stripe"
    );
    let first = first.unwrap_or_else(|_| panic!("the first publication panicked"));
    let second = second.unwrap_or_else(|_| panic!("the second publication panicked"));
    assert_eq!(first.application_id, 7);
    assert_eq!(second.application_id, 7);
    assert_ne!(
        first.receipt, second.receipt,
        "different Users and commits each need their own publication receipt"
    );
    let repository = state.lock().unwrap();
    assert_eq!(
        repository.published,
        vec![first_commit, second_commit.clone()]
    );
    assert_eq!(repository.tip.as_deref(), Some(second_commit.as_str()));
}

#[test]
fn same_commit_callers_wait_for_one_publication_and_reuse_its_receipt() {
    let platform = Platform::fresh();
    let application = "same-commit-board";
    let state = FakeRepository::new(11);
    let commit = commit_of(3);
    let (first_post_tx, first_post_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (second_application_read_tx, second_application_read_rx) = sync_channel(1);
    let (second_early_tx, second_early_rx) = sync_channel(1);
    let released = Arc::new(AtomicBool::new(false));
    let shared_platform = &platform;

    let SerializedPublication {
        first,
        second,
        early,
    } = thread::scope(|scope| {
        let first_state = Arc::clone(&state);
        let first_user = dana().id;
        let first_commit = commit.clone();
        let first = scope.spawn(move || {
            let get_state = Arc::clone(&first_state);
            let post_state = Arc::clone(&first_state);
            publish_with(
                shared_platform,
                &first_user,
                |target| fake_get(&get_state, application, target),
                |target, body| {
                    first_post_tx
                        .send(())
                        .expect("signal the first source POST");
                    release_rx
                        .recv_timeout(WAIT)
                        .expect("release the first source POST");
                    fake_post(&post_state, application, target, body)
                },
                application,
                &first_commit,
            )
        });
        first_post_rx
            .recv_timeout(WAIT)
            .expect("the first publication reached POST source");

        let second_state = Arc::clone(&state);
        let second_user = dana().id;
        let released_second = Arc::clone(&released);
        let second_commit = commit.clone();
        let second = scope.spawn(move || {
            let get_state = Arc::clone(&second_state);
            let post_state = Arc::clone(&second_state);
            publish_with(
                shared_platform,
                &second_user,
                |target| {
                    let response = fake_get(&get_state, application, target);
                    if target == format!("/v1/applications/{application}") {
                        second_application_read_tx
                            .send(())
                            .expect("signal the second Application read");
                    }
                    if target == format!("/v1/applications/{application}/pushes") {
                        second_early_tx
                            .send(())
                            .expect("signal a premature pushes read");
                    }
                    response
                },
                |target, body| {
                    if !released_second.load(Ordering::SeqCst) {
                        second_early_tx
                            .send(())
                            .expect("signal an early second source POST");
                        return fake_answer(409, &json!({ "error": { "reason": "stale-tip" } }));
                    }
                    fake_post(&post_state, application, target, body)
                },
                application,
                &second_commit,
            )
        });
        second_application_read_rx
            .recv_timeout(WAIT)
            .expect("the second publication read its Application");
        let early = second_early_rx.recv_timeout(LOCK_GRACE).is_ok();
        released.store(true, Ordering::SeqCst);
        release_tx.send(()).expect("release the first source POST");
        SerializedPublication {
            first: first.join(),
            second: second.join(),
            early,
        }
    });
    assert!(
        !early,
        "a same-commit caller read pushes or posted source before the repository lock was released"
    );
    let first = first.unwrap_or_else(|_| panic!("the first publication panicked"));
    let second = second.unwrap_or_else(|_| panic!("the second publication panicked"));
    assert_eq!(first.receipt, second.receipt);
    let repository = state.lock().unwrap();
    assert_eq!(repository.published.len(), 1);
    assert_eq!(
        repository.pushes_reads, 1,
        "the waiting caller reused the cached receipt without reading pushes again"
    );
    assert_eq!(repository.tip.as_deref(), Some(commit.as_str()));
}

#[test]
fn different_repositories_publish_on_different_stripes() {
    let platform = Platform::fresh();
    let first_application = "alpha-lock-board";
    let second_application = "beta-lock-board";
    let first_state = FakeRepository::new(1);
    let second_state = FakeRepository::new(2);
    let first_commit = commit_of(4);
    let second_commit = commit_of(5);
    let (first_post_tx, first_post_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let shared_platform = &platform;

    let StripePublicationPair { first, second } = thread::scope(|scope| {
        let state = Arc::clone(&first_state);
        let user = dana().id;
        let commit_for_thread = first_commit.clone();
        let first = scope.spawn(move || {
            let get_state = Arc::clone(&state);
            let post_state = Arc::clone(&state);
            publish_with(
                shared_platform,
                &user,
                |target| fake_get(&get_state, first_application, target),
                |target, body| {
                    first_post_tx
                        .send(())
                        .expect("signal the first repository POST");
                    release_rx
                        .recv_timeout(WAIT)
                        .expect("release the first repository POST");
                    fake_post(&post_state, first_application, target, body)
                },
                first_application,
                &commit_for_thread,
            )
        });
        first_post_rx
            .recv_timeout(WAIT)
            .expect("the first repository reached POST source");

        let state = Arc::clone(&second_state);
        let user = alice().id;
        let commit = second_commit.clone();
        let second = scope.spawn(move || {
            let get_state = Arc::clone(&state);
            let post_state = Arc::clone(&state);
            publish_with(
                shared_platform,
                &user,
                |target| fake_get(&get_state, second_application, target),
                |target, body| fake_post(&post_state, second_application, target, body),
                second_application,
                &commit,
            )
        });
        let second = second.join();
        release_tx
            .send(())
            .expect("release the first repository POST");
        StripePublicationPair {
            first: first.join(),
            second,
        }
    });
    let first = first.unwrap_or_else(|_| panic!("the first publication panicked"));
    let second = second.unwrap_or_else(|_| panic!("the second publication panicked"));
    assert_ne!(first.receipt, second.receipt);
    assert_eq!(first_state.lock().unwrap().published, vec![first_commit]);
    assert_eq!(second_state.lock().unwrap().published, vec![second_commit]);
}
