//! Measure concurrent admissions to one User's queue. Every submission is
//! scheduled an hour away so runtime activity cannot distort the timings.

use std::time::Instant;

use blackbox::api::{marked_bundle, version_body};
use blackbox::people::{alice, bob, installer};
use blackbox::{assert_api_error, scenario};
use serde_json::json;

#[test]
fn concurrent_submissions_share_a_single_users_queue_bound() {
    const PATH: &str = "/v1/applications/dispatch/jobs";
    let vm = scenario::vm();
    let owner = vm.api_as(&installer());
    owner.create_application("dispatch").expect_status(201);
    owner.share_with_everyone("dispatch");
    let mut version = version_body(&marked_bundle("queue"));
    version["declared_access"]["jobs"] = json!(["digest"]);
    owner.send_version("dispatch", &version).expect_status(201);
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
