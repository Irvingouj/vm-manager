//! The limits on the installation's page (CONTRACT.md, "Limits per
//! request: The Dashboard"): `data-vm-limits` holding one element for each
//! limit in the table's order, `data-vm-limit`, `data-vm-value`,
//! `data-vm-default`; the value, and for a limit that is set who set it and
//! when; words naming `vibe admin limits set`; no form. With the stand-in
//! and with OIDC.
//!
//! Red now: the page has no `data-vm-limits`.

use blackbox::admin_pages::INSTALLATION;
use blackbox::dashboard::{Dashboard, Page, oidc_page, oidc_sign_in, start};
use blackbox::limits::{LIMITS, one, set};
use blackbox::people::{administrator, alice};
use blackbox::sessions::{ADA, Installation, ada_administrator};

/// One limit as the page shows it.
#[derive(Debug)]
struct ShownLimit {
    name: String,
    value: String,
    default: String,
    text: String,
}

/// Fails unless the page has one `data-vm-limits`; its limits, in order.
fn limits_on(page: &Page) -> Vec<ShownLimit> {
    let root = page.root();
    let lists = root.with_attr("data-vm-limits");
    assert_eq!(lists.len(), 1, "one `data-vm-limits`\n{}", page.describe());
    let list = &lists[0];
    assert!(
        list.named("form").is_empty()
            && list.named("input").is_empty()
            && list.named("button").is_empty(),
        "the limits are read-only: no form\n{}",
        page.describe()
    );
    list.with_attr("data-vm-limit")
        .iter()
        .map(|e| ShownLimit {
            name: e.attr("data-vm-limit").unwrap_or_default().to_owned(),
            value: e.attr("data-vm-value").unwrap_or_default().to_owned(),
            default: e.attr("data-vm-default").unwrap_or_default().to_owned(),
            text: e.text(),
        })
        .collect()
}

/// Fails unless `shown` is the table's eight, each at its default.
fn assert_the_defaults(shown: &[ShownLimit]) {
    let names: Vec<&str> = shown.iter().map(|s| s.name.as_str()).collect();
    let wanted: Vec<&str> = LIMITS.iter().map(|l| l.name).collect();
    assert_eq!(names, wanted, "the table's order: {shown:?}");
    for (s, l) in shown.iter().zip(LIMITS) {
        assert_eq!(s.value, l.default.to_string(), "{s:?}");
        assert_eq!(s.default, l.default.to_string(), "{s:?}");
        assert!(
            s.text.replace(',', "").contains(&l.default.to_string()),
            "the value in the text: {s:?}"
        );
    }
}

/// Fails unless the page's words say a limit is changed with the tool.
fn assert_names_the_command(page: &Page) {
    assert!(
        page.body_text().contains("vibe admin limits set"),
        "the words name `vibe admin limits set`\n{}",
        page.describe()
    );
    assert!(
        page.forms()
            .iter()
            .all(|f| !format!("{f:?}").contains("limit")),
        "no form of the page changes a limit"
    );
}

#[test]
fn with_the_stand_in_the_page_shows_the_eight_and_who_set_one_and_when() {
    let vm = start();
    let dashboard = Dashboard::new(&vm, &administrator());
    let page = dashboard.page(INSTALLATION, 200, "the installation");
    assert_the_defaults(&limits_on(&page));
    assert_names_the_command(&page);

    set(&vm, "statement-rows", 500);
    let set_at = one(&vm, "statement-rows")["set_at"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let page = dashboard.page(INSTALLATION, 200, "after a set");
    let shown = limits_on(&page);
    let rows = shown
        .iter()
        .find(|s| s.name == "statement-rows")
        .unwrap_or_else(|| panic!("statement-rows on the page: {shown:?}"));
    assert_eq!(
        (rows.value.as_str(), rows.default.as_str()),
        ("500", "10000")
    );
    assert!(rows.text.contains("500"), "{rows:?}");
    assert!(
        rows.text.contains(&administrator().id),
        "who set it: {rows:?}"
    );
    let date = set_at.get(..10).unwrap_or_default();
    assert!(
        !date.is_empty() && rows.text.contains(date),
        "when ({set_at}): {rows:?}"
    );
    // A limit nobody set says nobody's name.
    let time = shown.iter().find(|s| s.name == "request-time").unwrap();
    assert!(!time.text.contains(&administrator().id), "{time:?}");
    // Somebody who is no administrator does not see the page, as before.
    let refused = Dashboard::new(&vm, &alice()).get(INSTALLATION);
    assert_ne!(refused.status, 200, "{}", refused.describe());
}

#[test]
fn with_oidc_the_page_shows_the_eight_at_their_defaults() {
    let at = Installation::start_with(&[], &[ada_administrator()], &[]);
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(&at, &mut browser, INSTALLATION, 200, "the installation");
    assert_the_defaults(&limits_on(&page));
    assert_names_the_command(&page);
}
