//! Going back is not refused by the load, and a load that fails in a
//! request is still the fixed `500` with an `uncaught` record that carries
//! its request (CONTRACT.md, "A Version is made only of a bundle that
//! loads": "Going back is not refused by this").
//!
//! Passes now; pins going back to a Version whose bundle no longer loads,
//! and the `500` of a load that fails in a request.

use blackbox::Vm;
use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::load::LoadsThenFails;
use blackbox::people::{alice, installer};
use blackbox::records::{event, request_of};
use serde_json::json;

#[test]
fn going_back_to_a_version_whose_bundle_no_longer_loads_is_taken_and_serves_the_fixed_500() {
    let vm = Vm::with_stand_in(&[]);
    let timed = LoadsThenFails::new();
    timed.install(&vm, "board");
    let api = vm.api_as(&installer());
    api.send_bundle_verified("board", &marked_bundle("second"))
        .expect_status(201);
    let served = vm.get_as(&alice(), "board", "/");
    assert_served_by(&vm, &served, "board", "second", 2);
    let back = api.post(
        "/v1/applications/board/go-back",
        &json!({ "from": 2, "to": 1 }),
    );
    back.expect_status(200);
    assert_eq!(back.json()["serving_version"], 1, "{}", back.text());
    let failed = vm.get_as(&alice(), "board", "/");
    failed.expect_status(500);
    let id = failed.request_id();
    let uncaught = vm.wait_for_record("the `uncaught` record of the request", |r| {
        event(r) == "uncaught" && request_of(r) == Some(id.as_str())
    });
    assert!(
        uncaught.to_string().contains("SECRET-LOAD-c3d9"),
        "{uncaught}"
    );
}
