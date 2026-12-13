//! Measure queue admission and foreground requests. Every submission is
//! scheduled an hour away so runtime activity cannot distort the timings.

use std::time::{Duration, Instant};

use blackbox::api::{marked_bundle, version_body};
use blackbox::people::{alice, bob, installer};
use blackbox::sessions::{ADA, Installation, post_as_tool};
use blackbox::{Response, assert_api_error, scenario};
use serde_json::{Value, json};

const PATH: &str = "/v1/applications/dispatch/jobs";

fn job_version() -> Value {
    let mut version = version_body(&marked_bundle("queue"));
    version["declared_access"]["jobs"] = json!(["digest"]);
    version
}

#[test]
fn concurrent_submissions_share_a_single_users_queue_bound() {
    let vm = scenario::vm();
    let owner = vm.api_as(&installer());
    owner.create_application("dispatch").expect_status(201);
    owner.share_with_everyone("dispatch");
    owner
        .send_version("dispatch", &job_version())
        .expect_status(201);
    let body = json!({"name":"digest", "every_seconds":3600});
    let submit = || {
        let api = vm.api_as(&alice());
        let start = Instant::now();
        let response = api.post(PATH, &body);
        (response, start.elapsed())
    };
    submit().0.expect_status(201);
    // Four concurrent clients, each with 26 requests. Five must lose
    // admission even if several clients observe the last free place.
    let start = Instant::now();
    let mut accepted = std::thread::scope(|scope| {
        let clients =
            [(); 4].map(|()| scope.spawn(|| std::array::from_fn::<_, 26, _>(|_| submit())));
        let mut timings = Vec::with_capacity(104);
        for client in clients {
            for (response, elapsed) in client.join().unwrap() {
                if response.status == 201 {
                    timings.push(elapsed);
                } else {
                    assert_api_error(&response, 409, "too-many");
                }
            }
        }
        timings
    });
    let elapsed = start.elapsed();
    assert_eq!(accepted.len(), 99);
    accepted.sort_unstable();
    println!(
        "Jobs 4 clients x 26 submissions total={elapsed:?}, 99 accepted median={:?} p95={:?}",
        accepted[49], accepted[94]
    );
    let listed = vm.api_as(&alice()).get(PATH).expect_status(200).json();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 100);
    vm.api_as(&bob()).post(PATH, &body).expect_status(201);
}

/// Time only the round trip. Verify the warmup and every measured answer.
fn measure(label: &str, mut request: impl FnMut() -> Response, verify: impl Fn(&Response)) {
    verify(&request());
    let mut samples = [Duration::ZERO; 51];
    for sample in &mut samples {
        let start = Instant::now();
        let response = request();
        *sample = start.elapsed();
        verify(&response);
    }
    samples.sort_unstable();
    println!(
        "Jobs OIDC {label} warm n=51 median={:.3}ms p95={:.3}ms",
        samples[25].as_secs_f64() * 1e3,
        samples[48].as_secs_f64() * 1e3
    );
}

#[test]
fn oidc_tool_submissions_and_ordinary_browser_requests_by_the_same_owner() {
    let at = Installation::start(&[]);
    let tool = at.tool_credential_for(ADA);
    post_as_tool(&at, &tool, "/v1/applications", &json!({"name":"dispatch"})).expect_status(201);
    post_as_tool(
        &at,
        &tool,
        "/v1/applications/dispatch/versions",
        &job_version(),
    )
    .expect_status(201);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, "dispatch", "/");
    let body = json!({"name":"digest", "every_seconds":3600});
    measure(
        "tool submission",
        || post_as_tool(&at, &tool, PATH, &body),
        |response| {
            let job = response.expect_status(201).json();
            assert_eq!(job["user"], ADA);
            assert_eq!(job["state"], "queued");
            assert_eq!(job["name"], "digest");
            assert_eq!(job["every_seconds"], 3600);
        },
    );
    measure(
        "browser",
        || at.get_json(&mut browser, "dispatch", "/"),
        |response| {
            let page = response.expect_status(200).json();
            assert_eq!(page["marker"], "queue");
            assert_eq!(page["user"]["id"], ADA);
            assert_eq!(page["whoami"]["ok"]["user"], page["user"]);
            assert_eq!(page["whoami"]["ok"]["request"], response.request_id());
        },
    );
    assert!(at.provider.grants("refresh_token").is_empty());
}
