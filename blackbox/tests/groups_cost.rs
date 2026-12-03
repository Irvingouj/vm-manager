//! What a decision costs with many Groups of the platform (CONTRACT.md,
//! "Groups of the platform: A Group of the platform: What a decision
//! costs"): a person who is a member of 1,000 Groups of the platform (the
//! bound) is answered an operation and `GET /v1/me` within the time the
//! contract gives a large list read from memory, `GET /v1/admin/grants`'s
//! 1 second ("Bounds of what is written: Writes of a Grant"), under the
//! rig's memory cap (`blackbox/src/memory_cap.rs`, 4 GiB).
//!
//! The Application is warmed first (one operation before the timed rounds),
//! so that what is timed is the decision, not the start of its process.

use std::time::{Duration, Instant};

use blackbox::groups::{MAX_GROUPS, fill, grant_ok, nth, platform_groups_of};
use blackbox::holders::two_applications_world;
use blackbox::lost_answer::who;
use blackbox::people::bob;
use blackbox::scenario::{RESOURCE, assert_rows, op};

/// `GET /v1/admin/grants` from memory (CONTRACT.md, "Writes of a Grant").
const LARGE_LIST_READ: Duration = Duration::from_secs(1);

#[test]
fn a_member_of_a_thousand_groups_is_answered_an_operation_and_me_within_a_second() {
    let s = two_applications_world();
    let began = Instant::now();
    fill(&s.vm, "g", 0, MAX_GROUPS, Some("bob"));
    eprintln!(
        "1,000 Groups of the platform made, bob in each, in {:?}",
        began.elapsed()
    );
    // The Grant is the last Group's, so that nothing is found early.
    grant_ok(&s.vm, RESOURCE, &nth("g", MAX_GROUPS - 1), "read");
    let bob = bob();
    // Warm: the first request of the Application starts its process, which
    // is not the cost the contract bounds.
    s.one(&bob, "viewer", &op("query", &who()));
    for round in 0..3 {
        let asked = Instant::now();
        let groups = platform_groups_of(&s.vm, &bob);
        let took = asked.elapsed();
        assert_eq!(groups.len(), MAX_GROUPS, "round {round}");
        assert!(
            took < LARGE_LIST_READ,
            "round {round}: GET /v1/me of a member of 1,000 Groups took {took:?}"
        );
        let asked = Instant::now();
        let (_, answer) = s.one(&bob, "viewer", &op("query", &who()));
        let took = asked.elapsed();
        assert_rows(
            &answer,
            &["who"],
            &serde_json::json!([[s.db.reader.role]]),
            "an operation of a member of 1,000 Groups",
        );
        assert!(
            took < LARGE_LIST_READ,
            "round {round}: an operation of a member of 1,000 Groups took {took:?}"
        );
        eprintln!("round {round}: the operation took {took:?}");
    }
}
