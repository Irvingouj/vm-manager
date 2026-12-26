//! Reading and setting the retention period on the platform's API
//! (CONTRACT.md, "Delete an Application, and restore it within the
//! retention period (#51): The retention period setting (#199)"):
//! `GET /v1/retention` by anyone signed in; `PUT` and `DELETE` by a
//! Platform administrator; the default object, the bounds and the malformed
//! bodies; the refusals in their order; the program's log; and a stored
//! row whose setter is no valid user id.
//!
//! Red now: there is no `/v1/retention` (`404` for every path).

use blackbox::admin;
use blackbox::api::{assert_json_content_type, assert_recent_rfc3339};
use blackbox::dashboard::allowed;
use blackbox::http::keys_of;
use blackbox::people::{administrator, alice, bob};
use blackbox::records::event;
use blackbox::retention;
use blackbox::{User, assert_api_error};
use serde_json::{Value, json};

fn without_changed(mut object: Value) -> Value {
    if let Some(members) = object.as_object_mut() {
        members.remove("changed");
    }
    object
}

#[test]
fn anyone_signed_in_reads_the_default_object_exactly() {
    let vm = admin::start();
    for user in [alice(), bob().in_groups(&["staff"]), administrator()] {
        let answer = retention::read_response(&vm, &user);
        assert_json_content_type(&answer);
        let object = answer.json();
        assert_eq!(
            keys_of(&object),
            retention::members(),
            "GET {} as {}",
            retention::PATH,
            user.id
        );
        retention::assert_default(&object);
    }
}

#[test]
fn not_signed_in_is_401_for_every_method_and_other_methods_are_405_for_any_signed_in_user() {
    let vm = admin::start();
    for method in ["GET", "PUT", "DELETE", "POST", "PATCH", "HEAD", "OPTIONS"] {
        let answer = retention::request(&vm, None, method).send();
        assert_eq!(
            answer.status,
            401,
            "{method} {} not signed in\n{}",
            retention::PATH,
            answer.describe()
        );
    }
    for method in ["POST", "PATCH", "HEAD", "OPTIONS"] {
        for user in [alice(), bob().in_groups(&["staff"]), administrator()] {
            let answer = retention::request(&vm, Some(&user), method).send();
            assert_eq!(
                answer.status,
                405,
                "{method} {} as {}\n{}",
                retention::PATH,
                user.id,
                answer.describe()
            );
            if method != "HEAD" {
                assert_api_error(&answer, 405, "method-not-allowed");
            }
            assert_eq!(
                allowed(&answer),
                ["DELETE", "GET", "PUT"],
                "{method} {}: `allow`\n{}",
                retention::PATH,
                answer.describe()
            );
        }
    }
}

#[test]
fn not_an_administrator_is_403_before_body_members_and_range() {
    let vm = admin::start();
    let not_administrators = [
        alice().in_groups(&["staff"]),
        bob(),
        User::new("Platform-Admins"),
        User::new(&administrator().id),
    ];
    for user in &not_administrators {
        for method in ["PUT", "DELETE"] {
            for body in [
                r#"{"days":5}"#,
                r#"{"days":999}"#,
                r#"{"days":"five"}"#,
                "not json",
            ] {
                let answer = retention::request(&vm, Some(user), method)
                    .header("content-type", "application/json")
                    .body(body)
                    .send();
                assert_api_error(&answer, 403, "not-an-administrator");
            }
        }
    }
    retention::assert_default(&retention::read(&vm, &alice()));
}

#[test]
fn a_body_over_16_mib_is_413_before_not_an_administrator() {
    let vm = admin::start();
    let too_large = vec![b' '; 16 * 1024 * 1024 + 1];
    for (user, method) in [
        (&alice(), "PUT"),
        (&alice(), "DELETE"),
        (&administrator(), "PUT"),
        (&administrator(), "DELETE"),
    ] {
        let answer = retention::request(&vm, Some(user), method)
            .header("content-type", "application/json")
            .body(too_large.as_slice())
            .send();
        assert_api_error(&answer, 413, "too-large");
    }
    retention::assert_default(&retention::read(&vm, &alice()));
}

#[test]
fn put_setting_the_default_stores_a_setter_and_repeating_or_putting_back_says_changed() {
    let vm = admin::start();
    retention::assert_default(&retention::read(&vm, &alice()));

    let first = retention::put_as(&vm, &administrator(), &json!(30));
    first.expect_status(200);
    assert_json_content_type(&first);
    let first = first.json();
    assert_eq!(keys_of(&first), retention::changed_members(), "{first}");
    assert_eq!(first["changed"], true, "{first}");
    assert_eq!(first["days"], 30, "{first}");
    assert_eq!(first["default"], 30, "{first}");
    assert_eq!(first["least"], 1, "{first}");
    assert_eq!(first["most"], 365, "{first}");
    assert_eq!(
        first["set_by"],
        administrator().id.as_str(),
        "setting 30 stores a setter, not null: {first}"
    );
    assert_recent_rfc3339(&first["set_at"], 300, "PUT /v1/retention set_at");

    let read = retention::read(&vm, &bob());
    assert_eq!(read["days"], 30, "{read}");
    assert_eq!(read["set_by"], first["set_by"], "{read}");
    assert_eq!(read["set_at"], first["set_at"], "{read}");

    let repeated = retention::put_as(&vm, &administrator(), &json!(30));
    repeated.expect_status(200);
    let repeated = repeated.json();
    assert_eq!(
        keys_of(&repeated),
        retention::changed_members(),
        "{repeated}"
    );
    assert_eq!(repeated["changed"], false, "{repeated}");
    assert_eq!(repeated["set_by"], first["set_by"], "{repeated}");
    assert_eq!(repeated["set_at"], first["set_at"], "{repeated}");

    let back = retention::delete_as(&vm, &administrator());
    back.expect_status(200);
    assert_json_content_type(&back);
    let back = back.json();
    assert_eq!(keys_of(&back), retention::changed_members(), "{back}");
    assert_eq!(back["changed"], true, "{back}");
    retention::assert_default(&without_changed(back));
    retention::assert_default(&retention::read(&vm, &alice()));

    let again = retention::delete_as(&vm, &administrator());
    again.expect_status(200);
    let again = again.json();
    assert_eq!(keys_of(&again), retention::changed_members(), "{again}");
    assert_eq!(again["changed"], false, "{again}");
    retention::assert_default(&without_changed(again));
}

#[test]
fn least_and_most_are_taken_and_one_past_either_or_a_bad_body_is_malformed_naming_days_and_range() {
    let vm = admin::start();
    for days in [1, 365] {
        let object = retention::set(&vm, days);
        assert_eq!(object["days"], days, "{object}");
        assert_eq!(object["changed"], true, "{object}");
    }
    for days in [0_u64, 366] {
        let answer = retention::put_as(&vm, &administrator(), &json!(days));
        assert_api_error(&answer, 400, "malformed");
        let message = answer.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let plain = message.replace(',', "");
        assert!(
            message.to_lowercase().contains("days") && plain.contains("1") && plain.contains("365"),
            "days {days}: the message names days and 1 to 365: {message:?}"
        );
        assert_eq!(
            retention::read(&vm, &alice())["days"],
            365,
            "days {days}: nothing changed"
        );
    }
    for body in [
        r#"{"days":1,"more":1}"#,
        r#"{}"#,
        r#"{"days":1.5}"#,
        r#"{"days":"5"}"#,
        r#"{"days":5e0}"#,
        r#"{"days":+5}"#,
        r#"{"days":-5}"#,
        r#"{"days":null}"#,
        r#"[5]"#,
        r#"5"#,
        "",
        "not json",
        r#"{"days":5} extra"#,
        r#"{"days":5,"days":6}"#,
    ] {
        let answer = retention::put_body(&vm, &administrator(), body);
        assert_api_error(&answer, 400, "malformed");
        let message = answer.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let plain = message.replace(',', "");
        assert!(
            message.to_lowercase().contains("days") && plain.contains("1") && plain.contains("365"),
            "body {body:?}: the message names days and 1 to 365: {message:?}"
        );
        assert_eq!(
            retention::read(&vm, &alice())["days"],
            365,
            "body {body:?}: nothing changed"
        );
    }
}

#[test]
fn the_log_says_each_change_and_nothing_when_nothing_changed() {
    let vm = admin::start();
    retention::set(&vm, 14);
    retention::set(&vm, 14);
    retention::put_back(&vm);
    retention::put_back(&vm);

    let set = vm.wait_for_record("a `retention-set` record", |r| event(r) == "retention-set");
    assert_eq!(set["days"], 14, "{set}");
    assert_eq!(set["by"], administrator().id.as_str(), "{set}");
    let back = vm.wait_for_record("a `retention-put-back` record", |r| {
        event(r) == "retention-put-back"
    });
    assert_eq!(back["by"], administrator().id.as_str(), "{back}");

    // A request after the four, so that the log has caught up with them.
    retention::read(&vm, &alice());
    let count = |name: &str| vm.records().iter().filter(|r| event(r) == name).count();
    assert_eq!(
        (count("retention-set"), count("retention-put-back")),
        (1, 1),
        "one record for each change, none when nothing changed"
    );

    let malformed = retention::put_body(&vm, &administrator(), r#"{"days":999}"#);
    assert_api_error(&malformed, 400, "malformed");
    retention::read(&vm, &alice());
    assert_eq!(
        count("retention-set"),
        1,
        "a malformed body changes nothing"
    );
}

#[test]
fn a_stored_row_whose_setter_is_no_valid_user_id_keeps_its_period_until_written_anew() {
    let vm = admin::start();
    let first = retention::set(&vm, 365);
    assert_eq!(first["changed"], true, "{first}");
    assert_eq!(first["days"], 365, "{first}");
    assert_eq!(first["set_by"], administrator().id.as_str(), "{first}");
    let original_set_at = first["set_at"].as_str().unwrap_or_default().to_owned();
    assert!(!original_set_at.is_empty(), "{first}");

    let invalid = "bad\u{7}setter";
    let rewritten = admin::rewrite_stored_text(&vm, &administrator().id, invalid);
    assert!(
        rewritten >= 1,
        "the harness's own check: the setter is stored as written"
    );
    let vm = vm.restart();

    let read = retention::read(&vm, &alice());
    assert_eq!(keys_of(&read), retention::members(), "{read}");
    assert_eq!(
        read["days"], 365,
        "a valid stored days still applies: {read}"
    );
    assert_eq!(read["default"], 30, "{read}");
    assert_eq!(read["least"], 1, "{read}");
    assert_eq!(read["most"], 365, "{read}");
    assert_eq!(
        read["set_by"],
        Value::Null,
        "an invalid setter is attributed to nobody: {read}"
    );
    assert_eq!(
        read["set_at"],
        original_set_at.as_str(),
        "the stored time stays: {read}"
    );

    // A deletion before the attribution is repaired uses the stored period.
    let api = vm.api_as(&alice());
    api.create_application("before-repair").expect_status(201);
    retention::delete_with_days(&api, "before-repair", 365);

    let repaired = retention::put_as(&vm, &administrator(), &json!(365));
    repaired.expect_status(200);
    let repaired = repaired.json();
    assert_eq!(
        keys_of(&repaired),
        retention::changed_members(),
        "{repaired}"
    );
    assert_eq!(repaired["changed"], true, "{repaired}");
    assert_eq!(repaired["days"], 365, "{repaired}");
    assert_eq!(
        repaired["set_by"],
        administrator().id.as_str(),
        "{repaired}"
    );
    assert_recent_rfc3339(&repaired["set_at"], 300, "repaired set_at");
    let repaired_set_at = repaired["set_at"].clone();

    let read = retention::read(&vm, &alice());
    assert_eq!(keys_of(&read), retention::members(), "{read}");
    assert_eq!(read["days"], 365, "{read}");
    assert_eq!(read["set_by"], administrator().id.as_str(), "{read}");
    assert_eq!(read["set_at"], repaired_set_at, "{read}");

    let repeated = retention::put_as(&vm, &administrator(), &json!(365));
    repeated.expect_status(200);
    let repeated = repeated.json();
    assert_eq!(repeated["changed"], false, "{repeated}");
    assert_eq!(repeated["set_by"], repaired["set_by"], "{repeated}");
    assert_eq!(repeated["set_at"], repaired["set_at"], "{repeated}");
}

#[test]
fn a_stored_row_of_30_days_with_an_invalid_setter_is_still_stored_not_default() {
    let vm = admin::start();
    let set = retention::set(&vm, 30);
    let set_at = set["set_at"].as_str().unwrap_or_default().to_owned();
    assert!(!set_at.is_empty(), "{set}");
    let rewritten = admin::rewrite_stored_text(&vm, &administrator().id, "bad\u{7}setter");
    assert!(
        rewritten >= 1,
        "the harness's own check: the setter is stored as written"
    );
    let vm = vm.restart();

    let read = retention::read(&vm, &alice());
    assert_eq!(keys_of(&read), retention::members(), "{read}");
    assert_eq!(read["days"], 30, "{read}");
    assert_eq!(read["default"], 30, "{read}");
    assert_eq!(read["least"], 1, "{read}");
    assert_eq!(read["most"], 365, "{read}");
    assert_eq!(read["set_by"], Value::Null, "{read}");
    assert_eq!(
        read["set_at"],
        set_at.as_str(),
        "a stored row of 30 days keeps its set_at and is not the default shape: {read}"
    );
}

#[test]
fn a_setting_survives_a_restart_until_it_is_put_back() {
    let vm = admin::start();
    let set = retention::set(&vm, 7);
    let set_at = set["set_at"].as_str().unwrap_or_default().to_owned();
    let vm = vm.restart();
    let read = retention::read(&vm, &alice());
    assert_eq!(read["days"], 7, "{read}");
    assert_eq!(read["default"], 30, "{read}");
    assert_eq!(read["set_by"], administrator().id.as_str(), "{read}");
    assert_eq!(read["set_at"], set_at, "{read}");

    retention::put_back(&vm);
    let vm = vm.restart();
    retention::assert_default(&retention::read(&vm, &alice()));
}
