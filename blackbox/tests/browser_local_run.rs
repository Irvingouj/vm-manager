//! The local run's test-User page, walked in a real browser (CONTRACT.md,
//! "A real browser in the gate: What it walks", 7; "The local loop, kept
//! running: Choosing the test User").
//!
//! Acceptance criteria: "In a real browser, as tests of the gate: ... the
//! local run's test-User page of `vm dev`".

use blackbox::dev::Dev;
use blackbox::firefox::{self, Firefox, Options};
use blackbox::local::{Local, OUTSIDER, dev_json, local_project, write_dev_json};
use blackbox::walks::{click_to_another_page, page_json, submit_button_for_user};
use serde_json::json;

const NAME: &str = "walk-board";
const REVIEWER: &str = "reviewer";

fn assert_context(browser: &mut Firefox, version: &serde_json::Value) {
    let text = browser.text();
    let (above, _) = text.split_once(OUTSIDER).expect("first test User");
    let label = format!("local Version {version}");
    assert!(
        above.contains(NAME)
            && above
                .split_once(&label)
                .is_some_and(|(_, tail)| !tail.starts_with(|c: char| c.is_ascii_digit())),
        "expected {NAME} and local Version {version} above the cards\n{text}"
    );
}

#[test]
fn the_browser_is_shown_the_test_users_chooses_one_by_its_form_and_then_another() {
    firefox::required();
    let local = Local::new();
    let project = local_project(&local.machine, NAME, &[]);
    let mut file = dev_json(&project.dir);
    file["users"]
        .as_array_mut()
        .expect("expected `users` in a new project's vibe.dev.json")
        .push(json!({ "id": REVIEWER, "displayName": "Rita Reviewer", "groups": [] }));
    write_dev_json(&project.dir, &file);
    let dev = Dev::start(&local, &project.dir, NAME);
    // `<application>.localhost` reaches the loopback address by itself.
    let mut browser = Firefox::start_with(&Options::default());
    let address = format!("http://{NAME}.localhost:{}/", dev.port);
    browser.navigate(&address);
    let url = url::Url::parse(&browser.url()).unwrap();
    assert_eq!(
        (url.host_str(), url.path()),
        (Some(format!("{NAME}.localhost").as_str()), "/_vm/test-user"),
        "expected the browser with no test User chosen shown the page of test Users\n{}",
        browser.describe()
    );
    assert_eq!(browser.status(), Some(200), "{}", browser.describe());
    let switch = format!("{address}_vm/test-user");
    assert_context(&mut browser, &dev.events("listening")[0]["version"]);
    assert_eq!(
        browser.script(
            "return Array.from(document.links).some(a => a.href === arguments[0] && a.checkVisibility());",
            &[json!(switch)],
        ),
        json!(true),
        "expected a bookmarkable link to {switch}"
    );
    let text = browser.text();
    for id in [OUTSIDER, REVIEWER] {
        assert!(
            text.contains(id),
            "expected the page to list the test User {id}\n{}",
            browser.describe()
        );
    }

    for chosen in [OUTSIDER, REVIEWER] {
        if chosen != OUTSIDER {
            let path = project.path("src/index.ts");
            let code = std::fs::read_to_string(&path).unwrap();
            let changed = code.replace("user: ctx.user().id", "user: ctx.user().id, rebuilt: true");
            assert_ne!(code, changed);
            std::fs::write(&path, changed).unwrap();
            browser.navigate(&switch);
            assert_eq!(browser.status(), Some(200));
            let rebuilt = dev.events("rebuilt");
            assert_eq!(rebuilt[0]["version"], json!(2));
            assert_context(&mut browser, &rebuilt[0]["version"]);

            let button = submit_button_for_user(&mut browser, REVIEWER);
            browser.script(
                "document.querySelector('[name=user][value=reviewer]').value = 'nobody-here';",
                &[],
            );
            click_to_another_page(&mut browser, &button);
            assert_eq!(browser.status(), Some(400));
            assert_context(&mut browser, &rebuilt[0]["version"]);
        }
        let button = submit_button_for_user(&mut browser, chosen);
        click_to_another_page(&mut browser, &button);
        let at = url::Url::parse(&browser.url()).unwrap();
        assert_eq!(
            (at.host_str(), at.path()),
            (Some(format!("{NAME}.localhost").as_str()), "/"),
            "expected the browser sent to the Application's page after choosing {chosen}\n{}",
            browser.describe()
        );
        assert_eq!(
            page_json(&mut browser),
            if chosen == OUTSIDER {
                json!({ "user": chosen })
            } else {
                json!({ "user": chosen, "rebuilt": true })
            },
            "expected the Application's page for {chosen}\n{}",
            browser.describe()
        );
    }
    drop(browser);
    dev.stop("INT").expect_code(0);
}
