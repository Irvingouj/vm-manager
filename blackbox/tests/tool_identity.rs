//! CONTRACT.md, "Signing in": the person sees their own directory details
//! before the id. Scripts still get the id, and the machine keeps no profile.

use blackbox::http::keys_of;
use blackbox::people::alice;
use blackbox::sessions::{ADA, GRACE, Installation, administered, me_as_tool};
use blackbox::tool::{Machine, bearer, sign_in_args};
use blackbox::{DOMAIN, Vm, VmOptions};
use serde_json::Value;

const SHOW_IDENTITY: &str = "Vibe-Show-Identity";
const CREDENTIAL_FIELDS: [&str; 5] = [
    "credential",
    "expires_at",
    "groups",
    "platform_administrator",
    "user",
];
const ME_FIELDS: [&str; 6] = [
    "directory_groups",
    "groups",
    "groups_read",
    "platform_administrator",
    "platform_groups",
    "user",
];

fn check_words(at: &Installation, identity: &str) {
    let machine = Machine::new();
    let signed_in = at.sign_in_tool_words(&machine, ADA);
    let who = machine.run(&["whoami"]).ok_text();
    let expected = format!("Signed in to {DOMAIN} as {identity},");
    for words in [&signed_in, &who] {
        assert!(
            words.starts_with(&expected),
            "expected {expected:?} in both commands; sign-in: {signed_in:?}, whoami: {who:?}"
        );
        assert!(words.contains("finance"), "{words:?}");
        assert!(words.contains("Platform administrator"), "{words:?}");
        assert!(!words.contains(['\x1b', '\u{202e}']), "{words:?}");
    }
}

#[test]
fn both_commands_lead_with_the_name_and_email() {
    let at = administered(&[]);
    check_words(&at, &format!("Ada Lovelace <ada@example.test> ({ADA})"));
}

#[test]
fn both_commands_name_a_user_in_no_group() {
    let at = administered(&[]);
    at.provider.set_groups(GRACE, &[]);
    let machine = Machine::new();
    let signed_in = at.sign_in_tool_words(&machine, GRACE);
    let who = machine.run(&["whoami"]).ok_text();
    let identity = format!("Grace Hopper <grace@example.test> ({GRACE})");
    let expected = format!("Signed in to {DOMAIN} as {identity}, in no Group.");
    for words in [signed_in, who] {
        assert!(words.starts_with(&expected), "{words:?}");
    }
}

#[test]
fn blank_details_leave_only_what_is_known() {
    let at = administered(&[]);
    at.provider.set_email(ADA, Some("   "));
    check_words(&at, &format!("Ada Lovelace ({ADA})"));
    at.provider.set_name(ADA, Some("   "));
    at.provider.set_email(ADA, Some("ada@example.test"));
    check_words(&at, &format!("<ada@example.test> ({ADA})"));
}

#[test]
fn a_reply_without_details_still_names_the_user_by_id() {
    let at = administered(&[]);
    at.provider.set_name(ADA, None);
    at.provider.set_email(ADA, None);
    check_words(&at, ADA);
}

#[test]
fn the_stand_in_still_shows_just_the_id() {
    let vm = Vm::start(&VmOptions::new().stand_in_sign_in());
    let machine = Machine::new();
    let args = sign_in_args(vm.address(), &alice());
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    for run in [machine.run(&args), machine.run(&["whoami"])] {
        let words = run.ok_text();
        let expected = format!("Signed in to {DOMAIN} as alice, in no Group.");
        assert!(words.starts_with(&expected), "{words:?}");
    }
}

#[test]
fn directory_text_cannot_control_the_terminal() {
    let at = administered(&[]);
    at.provider.set_name(ADA, Some("Ada\x1b[2J"));
    at.provider.set_email(ADA, Some("ada\u{202e}@example.test"));
    check_words(
        &at,
        &format!(r"Ada\u{{1b}}[2J <ada\u{{202e}}@example.test> ({ADA})"),
    );
}

fn me_with_identity(vm: &Vm, credential: &str) -> Value {
    let answer = bearer(vm, "/v1/me", credential)
        .header(SHOW_IDENTITY, "1")
        .send();
    assert_eq!(answer.status, 200);
    answer.json()
}

#[test]
fn only_the_authenticated_users_details_reach_the_two_api_replies() {
    let at = administered(&[]);
    let headers = [(SHOW_IDENTITY, "1")];
    let ada = at.tool_sign_in_with_headers(ADA, &headers);
    let grace = at.tool_sign_in_with_headers(GRACE, &headers);
    for ((credential, reply), id, name, email) in [
        (ada, ADA, "Ada Lovelace", "ada@example.test"),
        (grace, GRACE, "Grace Hopper", "grace@example.test"),
    ] {
        let me = me_with_identity(&at.vm, &credential);
        assert_eq!(
            keys_of(&reply),
            [
                "credential",
                "email",
                "expires_at",
                "groups",
                "name",
                "platform_administrator",
                "user"
            ]
        );
        assert_eq!(
            keys_of(&me),
            [
                "directory_groups",
                "email",
                "groups",
                "groups_read",
                "name",
                "platform_administrator",
                "platform_groups",
                "user"
            ]
        );
        for body in [reply, me] {
            assert_eq!(body["user"], id);
            assert_eq!(body["name"], name);
            assert_eq!(body["email"], email);
        }
    }
}

#[test]
fn requesting_details_at_sign_in_does_not_change_later_requests_without_the_header() {
    let at = administered(&[]);
    let (credential, _) = at.tool_sign_in_with_headers(ADA, &[(SHOW_IDENTITY, "1")]);
    let me = me_as_tool(&at, &credential);
    assert_eq!(keys_of(&me), ME_FIELDS);
    assert_eq!(me["user"], ADA);
}

#[test]
fn duplicate_combined_or_unexpected_identity_headers_disclose_no_details() {
    let at = administered(&[]);
    for headers in [
        &[(SHOW_IDENTITY, "1"), (SHOW_IDENTITY, "1")][..],
        &[(SHOW_IDENTITY, "1"), (SHOW_IDENTITY, "0")],
        &[(SHOW_IDENTITY, "1, 1")],
        &[(SHOW_IDENTITY, "01")],
        &[(SHOW_IDENTITY, "true")],
    ] {
        let (credential, reply) = at.tool_sign_in_with_headers(ADA, headers);
        let mut request = bearer(&at.vm, "/v1/me", &credential);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        let answer = request.send();
        assert_eq!(answer.status, 200, "{headers:?}");
        assert_eq!(keys_of(&reply), CREDENTIAL_FIELDS, "{headers:?}");
        assert_eq!(keys_of(&answer.json()), ME_FIELDS, "{headers:?}");
    }
}

#[test]
fn the_stand_in_adds_no_details_even_when_requested() {
    let vm = Vm::start(&VmOptions::new().stand_in_sign_in());
    let answer = vm
        .api_request("/v1/tool-credentials")
        .method("POST")
        .as_user(&alice())
        .header(SHOW_IDENTITY, "1")
        .send();
    assert_eq!(answer.status, 201);
    let reply = answer.json();
    assert_eq!(keys_of(&reply), CREDENTIAL_FIELDS);
    assert_eq!(reply["user"], alice().id);
    let me = me_with_identity(&vm, reply["credential"].as_str().unwrap());
    assert_eq!(keys_of(&me), ME_FIELDS);
    assert_eq!(me["user"], alice().id);
}

#[test]
fn scripts_get_the_id_and_neither_credentials_nor_request_logs_keep_details() {
    let at = administered(&[]);
    let machine = Machine::new();
    let signed_in = at.sign_in_tool(&machine, ADA);
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(
        keys_of(&signed_in),
        [
            "domain",
            "expires_at",
            "groups",
            "platform_administrator",
            "user"
        ]
    );
    assert_eq!(
        keys_of(&who),
        [
            "directory_groups",
            "domain",
            "groups",
            "groups_read",
            "platform_administrator",
            "platform_groups",
            "user"
        ]
    );
    for result in [signed_in, who] {
        assert_eq!(result["user"], ADA);
        assert_eq!(result["platform_administrator"], true);
    }
    at.assert_logged("request", &[("user", ADA.into())]);
    let file = machine.credential_file();
    for detail in ["Ada Lovelace", "ada@example.test"] {
        assert!(!machine.files_holding(detail).contains(&file));
        for record in at.logged("request") {
            assert!(!record.to_string().contains(detail), "{record}");
        }
    }
}
