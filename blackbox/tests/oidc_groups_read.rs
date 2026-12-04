//! Group information that is missing is said (CONTRACT.md, "The
//! administrators' list, and Group information that is missing: Group
//! information that is missing is said"), with the harness's identity
//! provider: each sign-in and each renewal reads a person's Groups to one
//! of four states, `read`, `elsewhere` (`_claim_names` names the claim, or
//! `hasgroups` is `true`), `unreadable` (the claim in another shape) and
//! `absent` (a claim whose value is `null` among them); in every state but `read` the person signs in with no Groups;
//! `GET <sign-in address>/me`, `GET /v1/me` and `vibe whoami` say the state;
//! the `groups-not-read` record at a sign-in, and at a renewal only when
//! the state changed; `GET /v1/oidc` counts the people by the state of
//! their last sign-in or renewal; the Dashboard's notice for `elsewhere`
//! and `unreadable`; the installation's page shows the four counts.
//!
//! Red now: nothing says `groups_read`, and there is no such record.

use std::time::{Duration, Instant};

use blackbox::admin_pages::INSTALLATION;
use blackbox::connection::shown;
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::oidc::Person;
use blackbox::people::{administrator, alice};
use blackbox::sessions::{ADA, Installation, ada_administrator, me_as_tool, wait_past};
use blackbox::tool::{Machine, bearer, signed_in_as};
use serde_json::{Value, json};

/// The four states.
const STATES: [&str; 4] = ["read", "elsewhere", "unreadable", "absent"];

/// A test person whose Groups claim makes this case, and the state it is.
struct Case {
    sub: &'static str,
    state: &'static str,
    person: Person,
}

/// One person for each way a state comes about.
fn cases() -> Vec<Case> {
    let bare = |sub: &str| {
        Person::new(sub)
            .named(sub)
            .email(&format!("{sub}@example.test"))
    };
    vec![
        Case {
            sub: "read-array",
            state: "read",
            person: bare("read-array").in_groups(&["finance"]),
        },
        Case {
            sub: "read-string",
            state: "read",
            person: bare("read-string").groups_claim(Some(json!("finance"))),
        },
        Case {
            sub: "read-empty",
            state: "read",
            person: bare("read-empty").in_groups(&[]),
        },
        Case {
            sub: "elsewhere-names",
            state: "elsewhere",
            person: bare("elsewhere-names")
                .groups_claim(None)
                .claim("_claim_names", json!({ "groups": "src1" }))
                .claim(
                    "_claim_sources",
                    json!({ "src1": { "endpoint": "https://graph.example.test/groups" } }),
                ),
        },
        Case {
            sub: "elsewhere-hasgroups",
            state: "elsewhere",
            person: bare("elsewhere-hasgroups")
                .groups_claim(None)
                .claim("hasgroups", json!(true)),
        },
        Case {
            sub: "unreadable-number",
            state: "unreadable",
            person: bare("unreadable-number").groups_claim(Some(json!(5))),
        },
        Case {
            sub: "unreadable-object",
            state: "unreadable",
            person: bare("unreadable-object").groups_claim(Some(json!({ "finance": true }))),
        },
        Case {
            sub: "unreadable-member",
            state: "unreadable",
            person: bare("unreadable-member").groups_claim(Some(json!(["finance", { "id": 1 }]))),
        },
        Case {
            sub: "unreadable-true",
            state: "unreadable",
            person: bare("unreadable-true").groups_claim(Some(json!(true))),
        },
        Case {
            sub: "absent",
            state: "absent",
            person: bare("absent").groups_claim(None),
        },
        Case {
            sub: "absent-null",
            state: "absent",
            person: bare("absent-null").groups_claim(Some(Value::Null)),
        },
    ]
}

/// Ada (a Platform administrator) and every case's person at the provider,
/// OIDC connected, `vibe serve` given `more`.
fn with_everyone(more: &[&str]) -> Installation {
    let mut people = vec![ada_administrator()];
    people.extend(cases().into_iter().map(|c| c.person));
    Installation::start_with(&[], &people, more)
}

#[test]
fn each_state_signs_in_with_no_groups_but_read_s_and_me_and_the_api_say_it() {
    // Red now: nothing says `groups_read`.
    let at = with_everyone(&[]);
    for case in cases() {
        let mut browser = at.browser_as(case.sub);
        oidc_sign_in(&at, &mut browser);
        let me = at.me(&mut browser);
        assert_eq!(me.status, 200, "{}: {}", case.sub, me.describe());
        let me = me.json();
        assert_eq!(me["groups_read"], case.state, "{}: /me {me}", case.sub);
        let groups = if matches!(case.sub, "read-array" | "read-string") {
            json!(["finance"])
        } else {
            json!([])
        };
        assert_eq!(me["groups"], groups, "{}: the Groups read", case.sub);
        let credential = at.tool_credential_for(case.sub);
        let api = me_as_tool(&at, &credential);
        assert_eq!(
            api["groups_read"], case.state,
            "{}: GET /v1/me {api}",
            case.sub
        );
    }
}

#[test]
fn whoami_says_the_state() {
    // Red now: nothing says `groups_read`.
    let at = with_everyone(&[]);
    for case in cases().into_iter().filter(|c| {
        matches!(
            c.sub,
            "read-array" | "elsewhere-names" | "unreadable-number" | "absent"
        )
    }) {
        let machine = Machine::new();
        at.sign_in_tool(&machine, case.sub);
        let who = machine.run(&["whoami", "--json"]).ok_json();
        assert_eq!(who["groups_read"], case.state, "{}: {who}", case.sub);
        machine.run(&["whoami"]).ok_text();
    }
}

#[test]
fn with_the_stand_in_the_state_is_read() {
    // Red now: nothing says `groups_read`.
    let vm = blackbox::admin::start();
    let me = vm.api_as(&alice()).me();
    assert_eq!(me.json()["groups_read"], "read", "{}", me.describe());
    let machine = signed_in_as(&vm, &administrator());
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["groups_read"], "read", "{who}");
}

#[test]
fn every_sign_in_whose_state_is_not_read_writes_groups_not_read_with_the_claim() {
    // Red now: no such record.
    let at = with_everyone(&[]);
    for case in cases() {
        at.tool_credential_for(case.sub);
    }
    for case in cases().into_iter().filter(|c| c.state != "read") {
        at.assert_logged(
            "groups-not-read",
            &[
                ("user", json!(case.sub)),
                ("state", json!(case.state)),
                ("claim", json!("groups")),
            ],
        );
    }
    let records = at.logged("groups-not-read");
    for case in cases().into_iter().filter(|c| c.state == "read") {
        assert!(
            !records.iter().any(|r| r["user"] == case.sub),
            "no record for {} (read): {records:?}",
            case.sub
        );
    }
    assert!(
        !records.iter().any(|r| r["user"] == ADA),
        "no record for Ada: {records:?}"
    );
}

#[test]
fn at_a_renewal_the_record_is_written_only_when_the_state_changed() {
    // Red now: no such record.
    let at = Installation::start_with(
        &[],
        &[
            Person::new("flips").in_groups(&["finance"]),
            Person::new("stays-absent").groups_claim(None),
        ],
        &["--session-renewal", "3"],
    );
    let flips = at.tool_credential_for("flips");
    let absent = at.tool_credential_for("stays-absent");
    let signed_in = Instant::now();
    at.assert_logged(
        "groups-not-read",
        &[("user", json!("stays-absent")), ("state", json!("absent"))],
    );
    at.provider.set_groups_claim("flips", Some(json!(7)));
    wait_past(signed_in, Duration::from_secs(3));
    assert_eq!(
        me_as_tool(&at, &flips)["groups_read"],
        "unreadable",
        "after the renewal"
    );
    assert_eq!(me_as_tool(&at, &absent)["groups_read"], "absent");
    at.assert_logged(
        "groups-not-read",
        &[("user", json!("flips")), ("state", json!("unreadable"))],
    );
    let renewed = Instant::now();
    wait_past(renewed, Duration::from_secs(3));
    me_as_tool(&at, &flips);
    me_as_tool(&at, &absent);
    let of = |sub: &str| {
        at.logged("groups-not-read")
            .into_iter()
            .filter(|r| r["user"] == sub)
            .count()
    };
    assert_eq!(
        of("stays-absent"),
        1,
        "the state never changed: one record, at the sign-in"
    );
    assert_eq!(of("flips"), 1, "one change, one record");
}

#[test]
fn get_oidc_counts_the_people_by_the_state_of_their_last_sign_in() {
    // Red now: no `groups_read` in GET /v1/oidc.
    let at = with_everyone(&[]);
    let admin = at.tool_credential_for(ADA);
    for case in cases() {
        at.tool_credential_for(case.sub);
    }
    // Twice: a person is counted once.
    at.tool_credential_for("absent");
    let answer = bearer(&at.vm, "/v1/oidc", &admin).send();
    assert_eq!(answer.status, 200, "{}", shown(&answer, &[]));
    let counts = &answer.json()["groups_read"];
    let mut want = serde_json::Map::new();
    for state in STATES {
        let n = cases().iter().filter(|c| c.state == state).count() + usize::from(state == "read");
        want.insert(state.to_owned(), json!(n));
    }
    // "the counts of `GET /v1/oidc` ... gain `asked` and `refused`" (CONTRACT.md,
    // "Asking the directory for a person's Groups"): none here.
    want.insert("asked".to_owned(), json!(0));
    want.insert("refused".to_owned(), json!(0));
    assert_eq!(*counts, Value::Object(want), "Ada is read too");
}

#[test]
fn the_dashboard_s_list_has_a_notice_for_elsewhere_and_unreadable_only() {
    // Red now: no notice.
    let at = with_everyone(&[]);
    for case in cases() {
        let mut browser = at.browser_as(case.sub);
        let (_, page) = oidc_sign_in(&at, &mut browser);
        let notices: Vec<String> = page
            .root()
            .with_attr("data-vm-groups-notice")
            .iter()
            .map(|e| {
                e.attr("data-vm-groups-notice")
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        let want: Vec<String> = if matches!(case.state, "elsewhere" | "unreadable") {
            vec![case.state.to_owned()]
        } else {
            Vec::new()
        };
        assert_eq!(notices, want, "{}\n{}", case.sub, page.describe());
        if !want.is_empty() {
            let text = page.root().with_attr("data-vm-groups-notice")[0].text();
            assert!(!text.trim().is_empty(), "{}: words", case.sub);
        }
    }
}

#[test]
fn the_installation_s_page_shows_the_four_counts() {
    // Red now: no counts on the page.
    let at = with_everyone(&[]);
    for case in cases() {
        at.tool_credential_for(case.sub);
    }
    let admin = at.tool_credential_for(ADA);
    let counts = bearer(&at.vm, "/v1/oidc", &admin).send().json()["groups_read"].clone();
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(&at, &mut browser, INSTALLATION, 200, "the installation");
    let found = page.root().with_attr("data-vm-groups-read");
    let [element] = found.as_slice() else {
        panic!("one `data-vm-groups-read`\n{}", page.describe());
    };
    for state in STATES {
        let shown = element.attr(&format!("data-vm-count-{state}"));
        assert_eq!(
            shown.map(str::to_owned),
            counts[state].as_u64().map(|n| n.to_string()),
            "data-vm-count-{state}\n{}",
            page.describe()
        );
    }
}
