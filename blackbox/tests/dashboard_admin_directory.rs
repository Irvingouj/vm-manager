//! The installation's page and the directory (CONTRACT.md, "Asking the
//! directory for a person's Groups": "The installation's page shows the
//! directory's kind, `ask` or the key's `client_email` and `key_id`, and
//! never the key"; when anybody is `refused`, "an element
//! `data-vm-directory-refused="<status>"` with the code in words"; "the
//! installation's page says so beside the directory, in an element
//! `data-vm-directory-entries`, when entries of the source `directory`
//! exist"). The Google key's address, id and absence from the page are in
//! `directory_connect.rs`; the Groups section's list of directory Groups in
//! `directory_names.rs`.
//!
//! Red now: the page says nothing of a directory.

use blackbox::admin_pages::INSTALLATION;
use blackbox::dashboard::Page;
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::directory::{Reply, elsewhere, entra_world, grant_to_group, register};
use blackbox::sessions::{ADA, Installation};
use serde_json::json;

fn installation_page(at: &Installation) -> Page {
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(at, &mut browser);
    oidc_page(at, &mut browser, INSTALLATION, 200, "the installation")
}

#[test]
fn the_installation_s_page_shows_entra_and_its_ask() {
    // Red now: nothing of a directory on the page.
    let (at, _graph) = entra_world(&[], Some("always"), &[]);
    let text = installation_page(&at).root().text();
    assert!(
        text.to_lowercase().contains("entra") && text.contains("always"),
        "the directory's kind and `ask`: {text}"
    );
}

#[test]
fn when_anybody_is_refused_the_page_says_what_the_directory_answered_last() {
    // Red now: nobody is `refused`.
    let (at, graph) = entra_world(&[elsewhere("denied")], None, &[]);
    graph.reply(
        "denied",
        Reply::Error {
            status: 403,
            body: json!({ "error": { "code": "Authorization_RequestDenied" } }),
        },
    );
    let before = installation_page(&at);
    assert!(
        before
            .root()
            .with_attr("data-vm-directory-refused")
            .is_empty(),
        "nobody refused yet"
    );
    at.tool_credential_for("denied");
    let after = installation_page(&at);
    let found = after.root().with_attr("data-vm-directory-refused");
    let [element] = found.as_slice() else {
        panic!("one `data-vm-directory-refused`\n{}", after.describe());
    };
    assert_eq!(element.attr("data-vm-directory-refused"), Some("403"));
    assert!(
        element.text().contains("Authorization_RequestDenied"),
        "the code in words: {}",
        element.text()
    );
}

#[test]
fn the_page_says_beside_the_directory_when_entries_of_the_source_directory_exist() {
    // Red now: no `data-vm-directory-entries`.
    let (at, _graph) = entra_world(&[], None, &[]);
    assert!(
        installation_page(&at)
            .root()
            .with_attr("data-vm-directory-entries")
            .is_empty(),
        "no entry of the source `directory` yet"
    );
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    let page = installation_page(&at);
    let found = page.root().with_attr("data-vm-directory-entries");
    assert_eq!(found.len(), 1, "{}", page.describe());
    assert!(!found[0].text().is_empty(), "words");
}
