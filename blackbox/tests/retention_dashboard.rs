//! The retention period on the installation's page (CONTRACT.md, "Delete
//! an Application, and restore it within the retention period (#51): The
//! retention period setting (#199)"): one element `data-vm-retention` with
//! `data-vm-days` and `data-vm-default="30"`, its text saying the number of
//! days, that it is the default when unset, and when set who set it and the
//! date; words naming `vibe admin retention set`; and read-only, with no
//! form, input or button in it and no form of the page changing it. With
//! the stand-in and with OIDC.
//!
//! Red now: the page has no `data-vm-retention`.

use blackbox::admin_pages::INSTALLATION;
use blackbox::dashboard::{Dashboard, oidc_page, oidc_sign_in, start};
use blackbox::people::{administrator, alice};
use blackbox::retention::{self, assert_dashboard_retention};
use blackbox::sessions::{ADA, Installation, ada_administrator};

#[test]
fn with_the_stand_in_the_page_shows_the_period_and_who_set_it_and_when() {
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(INSTALLATION, 200, "the installation");
    let text = assert_dashboard_retention(&page, 30);
    assert!(text.contains("30"), "the number of days: {text}");
    assert!(
        text.to_lowercase().contains("default"),
        "the default: {text}"
    );
    assert!(
        !text.contains(&administrator().id),
        "nobody set the default: {text}"
    );

    let set = retention::set(&vm, 5);
    let set_at = set["set_at"].as_str().unwrap_or_default();
    let date = set_at.get(..10).unwrap_or_default();
    assert!(!date.is_empty(), "{set}");
    let page = dashboard.page(INSTALLATION, 200, "after a set");
    let text = assert_dashboard_retention(&page, 5);
    assert!(text.contains("5"), "the number of days: {text}");
    assert!(text.contains(&administrator().id), "who set it: {text}");
    assert!(text.contains(date), "when ({set_at}): {text}");

    retention::put_back(&vm);
    let page = dashboard.page(INSTALLATION, 200, "after putting it back");
    let text = assert_dashboard_retention(&page, 30);
    assert!(
        !text.contains(&administrator().id),
        "unset names nobody: {text}"
    );

    let refused = Dashboard::new(&vm, &alice()).get(INSTALLATION);
    assert_ne!(refused.status, 200, "{}", refused.describe());
}

#[test]
fn with_oidc_the_page_shows_the_period_at_the_default() {
    let at = Installation::start_with(&[], &[ada_administrator()], &[]);
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(&at, &mut browser, INSTALLATION, 200, "the installation");
    let text = assert_dashboard_retention(&page, 30);
    assert!(text.contains("30"), "the number of days: {text}");
    assert!(
        text.to_lowercase().contains("default"),
        "the default: {text}"
    );
}
