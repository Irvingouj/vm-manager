//! End-to-end Contributor writes on one warm installation. Each sample
//! changes sharing, deploys the next Version, then goes back to Version 1.
//! Eight samples and one warm-up keep the cost bounded even while red.

use std::time::Instant;

use blackbox::api::{assert_served_by, marked_bundle, version_body};
use blackbox::logs::{from_to, go_back};
use blackbox::people::{alice, bob};
use blackbox::scenario::vm;
use blackbox::sharing::{BOARD, add, remove, user};

#[test]
fn time_accepted_contributor_writes() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application(BOARD).expect_status(201);
    api.send_bundle_verified(BOARD, &marked_bundle("first"))
        .expect_status(201);
    let next = version_body(&marked_bundle("later"));
    let share = add(&[user(&bob().id)]);
    let unshare = remove(&[user(&bob().id)]);
    for sample in 0..=8 {
        let (change, changed) = if sample % 2 == 0 {
            (&share, "added")
        } else {
            (&unshare, "removed")
        };
        let start = Instant::now();
        let shared = api.change_sharing(BOARD, change);
        let sharing_us = start.elapsed().as_micros();
        shared.expect_status(200);
        assert_eq!(shared.json()[changed][0]["user"], bob().id);

        let start = Instant::now();
        let sent = api.send_version_verified(BOARD, &next);
        let version_us = start.elapsed().as_micros();
        sent.expect_status(201);
        let number = sample + 2;
        assert_eq!(sent.json()["number"], number);

        let back = from_to(number, Some(1));
        let start = Instant::now();
        let returned = go_back(&api, BOARD, &back);
        let go_back_us = start.elapsed().as_micros();
        returned.expect_status(200);
        assert_eq!(returned.json()["serving_version"], 1);
        if sample > 0 {
            eprintln!(
                "MEASURED contributor sample={sample} sharing_us={sharing_us} go_back_us={go_back_us} version_us={version_us}"
            );
        }
    }
    assert_served_by(&vm, &vm.get_as(&bob(), BOARD, "/"), BOARD, "first", 1);
}
