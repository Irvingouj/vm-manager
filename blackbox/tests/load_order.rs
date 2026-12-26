//! Where the load's refusal stands in the order of refusals (CONTRACT.md,
//! "A Version is made only of a bundle that loads: The refusal": after
//! `malformed`, `not-a-contributor` and `migrations-diverged`, before
//! everything that touches the own database).
//!
//! Red now for the last test: a bundle that does not load is a Version, so
//! the migration's refusal is answered.

use blackbox::api::version_body;
use blackbox::assert_api_error;
use blackbox::load::assert_refused;
use blackbox::own_database::{Migration, Own, standard, version_body_with_migrations};
use blackbox::people::bob;

const THROWS: &str = "throw new Error(\"ORDER-BOOM\");\n";

#[test]
fn malformed_not_a_contributor_and_migrations_diverged_come_before_the_load() {
    let own = Own::start();
    own.install("board", &standard());
    // Malformed: a member the body does not have.
    let mut body = own
        .api()
        .verified_version_body("board", &version_body(THROWS));
    body["extra"] = serde_json::json!(1);
    assert_api_error(&own.send_body_raw("board", &body), 400, "malformed");
    // Not a Contributor.
    let as_bob = own.vm.api_as(&bob().in_groups(&["staff"]));
    assert_api_error(
        &as_bob.send_version_raw(
            "board",
            &version_body_with_migrations(THROWS, &[], &standard()),
        ),
        403,
        "not-a-contributor",
    );
    // Migrations that diverge (an empty list).
    assert_api_error(
        &own.send_body_verified("board", &version_body_with_migrations(THROWS, &[], &[])),
        409,
        "migrations-diverged",
    );
}

#[test]
fn a_bundle_that_does_not_load_with_a_migration_that_would_be_refused_is_the_load_s_refusal() {
    let own = Own::start();
    own.create("fresh");
    let refused_migration = Migration::new("0000_commit_early", &["COMMIT;"]);
    let answer = own.send_body_verified(
        "fresh",
        &version_body_with_migrations(THROWS, &[], &[refused_migration]),
    );
    assert_refused(&answer, "load-threw");
    assert!(
        own.find_own_database("fresh").is_none(),
        "no own database made"
    );
}
