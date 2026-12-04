//! Reading and setting the limits on the platform's API (CONTRACT.md,
//! "Limits per request": "The limits", "Reading and setting them"):
//! `GET /v1/limits` by anyone signed in; `PUT` and `DELETE
//! /v1/limits/<name>` by a Platform administrator; the refusals in their
//! order; the program's log.
//!
//! Red now: there is no `/v1/limits` (`404` for every path).

use blackbox::User;
use blackbox::admin;
use blackbox::assert_api_error;
use blackbox::http::keys_of;
use blackbox::limits::{
    LIMITS, LIMITS_PATH, delete_as, limit, one, path_of, put_as, put_back, read, request, set,
};
use blackbox::people::{administrator, alice, bob, mallory};
use blackbox::records::event;
use serde_json::{Value, json};

const MEMBERS: [&str; 8] = [
    "default", "least", "most", "name", "set_by", "set_at", "unit", "value",
];

fn members() -> Vec<String> {
    let mut members: Vec<String> = MEMBERS.iter().map(|m| (*m).to_owned()).collect();
    members.sort();
    members
}

/// Fails unless `object` is the limit `name` as nobody set it.
fn assert_default(object: &Value, name: &str) {
    let l = limit(name);
    assert_eq!(keys_of(object), members(), "{object}");
    assert_eq!(
        object,
        &json!({
            "name": l.name, "value": l.default, "default": l.default, "unit": l.unit,
            "least": l.least, "most": l.most, "set_by": null, "set_at": null,
        }),
        "the limit {name} as nobody set it"
    );
}

#[test]
fn anyone_signed_in_reads_the_eight_limits_in_the_table_s_order() {
    let vm = admin::start();
    for user in [alice(), bob().in_groups(&["staff"]), administrator()] {
        let limits = read(&vm, &user);
        let names: Vec<&str> = limits.iter().filter_map(|l| l["name"].as_str()).collect();
        let wanted: Vec<&str> = LIMITS.iter().map(|l| l.name).collect();
        assert_eq!(names, wanted, "as {}", user.id);
        for object in &limits {
            assert_default(object, object["name"].as_str().unwrap_or_default());
        }
    }
    let answer = request(&vm, Some(&alice()), "GET", LIMITS_PATH).send();
    let keys = keys_of(&answer.json());
    assert_eq!(keys, ["limits"], "{}", answer.describe());
}

#[test]
fn not_signed_in_is_401_and_another_method_on_the_list_is_405() {
    let vm = admin::start();
    for (method, path) in [
        ("GET", LIMITS_PATH.to_owned()),
        ("PUT", path_of("request-time")),
        ("DELETE", path_of("request-time")),
    ] {
        let answer = request(&vm, None, method, &path).send();
        assert_eq!(answer.status, 401, "{method} {path}\n{}", answer.describe());
    }
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        for user in [alice(), administrator()] {
            let answer = request(&vm, Some(&user), method, LIMITS_PATH).send();
            assert_eq!(
                answer.status,
                405,
                "{method} {LIMITS_PATH} as {}\n{}",
                user.id,
                answer.describe()
            );
        }
    }
}

#[test]
fn a_put_is_changed_then_not_changed_and_keeps_who_and_when() {
    let vm = admin::start();
    let first = set(&vm, "request-time", 60);
    assert_eq!(first["changed"], true, "{first}");
    assert_eq!(first["value"], 60, "{first}");
    assert_eq!(first["set_by"], administrator().id.as_str(), "{first}");
    assert!(first["set_at"].is_string(), "{first}");
    let again = put_as(&vm, &administrator(), "request-time", &json!(60));
    again.expect_status(200);
    let again = again.json();
    assert_eq!(again["changed"], false, "{again}");
    assert_eq!(
        (&again["set_by"], &again["set_at"]),
        (&first["set_by"], &first["set_at"]),
        "who and when as they were"
    );
    let read_back = one(&vm, "request-time");
    assert_eq!(read_back["value"], 60);
    assert_eq!(read_back["default"], 30);
    assert_eq!(read_back["set_at"], first["set_at"]);
    // A limit set to its default number is set, not put back.
    let at_default = set(&vm, "statement-rows", 10_000);
    assert_eq!(at_default["changed"], true, "{at_default}");
    assert_eq!(
        at_default["set_by"],
        administrator().id.as_str(),
        "{at_default}"
    );
    assert!(one(&vm, "statement-rows")["set_by"].is_string());
}

#[test]
fn a_delete_puts_back_and_is_not_changed_when_nobody_had_set_it() {
    let vm = admin::start();
    let never = put_back(&vm, "response-size");
    assert_eq!(never["changed"], false, "{never}");
    set(&vm, "response-size", 2);
    let back = put_back(&vm, "response-size");
    assert_eq!(back["changed"], true, "{back}");
    let mut object = back;
    if let Some(o) = object.as_object_mut() {
        o.remove("changed");
    }
    assert_default(&object, "response-size");
    assert_default(&one(&vm, "response-size"), "response-size");
    assert_eq!(put_back(&vm, "response-size")["changed"], false);
}

#[test]
fn least_and_most_are_taken_and_one_past_either_is_malformed_naming_the_range() {
    let vm = admin::start();
    for l in LIMITS {
        for value in [l.least, l.most] {
            let answer = put_as(&vm, &administrator(), l.name, &json!(value));
            assert_eq!(
                answer.status,
                200,
                "{} {value}\n{}",
                l.name,
                answer.describe()
            );
        }
        for value in [l.least - 1, l.most + 1] {
            let answer = put_as(&vm, &administrator(), l.name, &json!(value));
            assert_api_error(&answer, 400, "malformed");
            let message = answer.json()["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let plain = message.replace(',', "");
            assert!(
                plain.contains(&l.least.to_string())
                    && plain.contains(&l.most.to_string())
                    && message.contains(l.unit),
                "{} {value}: the message says the range and unit: {message:?}",
                l.name
            );
        }
        put_back(&vm, l.name);
    }
}

#[test]
fn every_body_that_is_not_the_object_is_malformed_and_nothing_changes() {
    let vm = admin::start();
    for body in [
        r#"{"value":5,"more":1}"#,
        r#"{}"#,
        r#"{"value":1.5}"#,
        r#"{"value":"5"}"#,
        r#"{"value":5e0}"#,
        r#"{"value":+5}"#,
        r#"{"value":-5}"#,
        r#"{"value":null}"#,
        r#"[5]"#,
        r#"5"#,
        "",
        "not json",
    ] {
        let answer = request(&vm, Some(&administrator()), "PUT", &path_of("request-time"))
            .header("content-type", "application/json")
            .body(body)
            .send();
        assert_api_error(&answer, 400, "malformed");
        assert_default(&one(&vm, "request-time"), "request-time");
    }
}

#[test]
fn a_name_that_is_no_limit_s_and_the_empty_one_are_404() {
    // The first loop passes now, for the wrong reason (no route at all);
    // what follows it is red now.
    let vm = admin::start();
    for name in ["no-such-limit", "Request-Time", "request-time ", ""] {
        let path = path_of(&name.replace(' ', "%20"));
        for method in ["PUT", "DELETE"] {
            let answer = request(&vm, Some(&administrator()), method, &path)
                .json(&json!({ "value": 5 }))
                .send();
            assert_api_error(&answer, 404, "not-found");
        }
    }
    // Red now (the order the chapter promises, which today's `404` of an
    // API with no such path does not show): a good body as somebody who is
    // no administrator is `403` before the name is looked at, and the same
    // request is then `404` for the administrator, an existing limit `200`.
    // `put_as` sends `{ "value": <this> }`.
    let good = json!(5);
    let answer = put_as(&vm, &alice(), "no-such-limit", &good);
    assert_api_error(&answer, 403, "not-an-administrator");
    assert_api_error(
        &put_as(&vm, &administrator(), "no-such-limit", &good),
        404,
        "not-found",
    );
    put_as(&vm, &administrator(), "request-time", &good).expect_status(200);
}

/// Everyone signed in who is not a Platform administrator.
fn not_administrators() -> Vec<User> {
    vec![
        alice().in_groups(&["staff"]),
        bob(),
        mallory().in_groups(&["Platform-Admins"]),
        User::new(&administrator().id),
    ]
}

#[test]
fn not_an_administrator_is_403_before_404_400_and_405() {
    let vm = admin::start();
    for user in not_administrators() {
        for method in ["PUT", "DELETE", "POST", "PATCH", "GET"] {
            for name in ["request-time", "no-such-limit", ""] {
                for body in [r#"{"value":60}"#, r#"{"value":1e9}"#, "not json"] {
                    let answer = request(&vm, Some(&user), method, &path_of(name))
                        .header("content-type", "application/json")
                        .body(body)
                        .send();
                    assert_api_error(&answer, 403, "not-an-administrator");
                }
            }
        }
    }
    assert_default(&one(&vm, "request-time"), "request-time");
    // The administrator gets `405` for another method on a limit.
    for method in ["POST", "PATCH", "GET"] {
        let answer = request(
            &vm,
            Some(&administrator()),
            method,
            &path_of("request-time"),
        )
        .send();
        assert_eq!(answer.status, 405, "{method}\n{}", answer.describe());
    }
}

#[test]
fn the_program_s_log_says_each_change_and_nothing_when_nothing_changed() {
    let vm = admin::start();
    set(&vm, "statement-time", 15);
    set(&vm, "statement-time", 15);
    put_back(&vm, "statement-time");
    put_back(&vm, "statement-time");
    let set_record = vm.wait_for_record("a `limit-set` record", |r| event(r) == "limit-set");
    assert_eq!(set_record["limit"], "statement-time", "{set_record}");
    assert_eq!(set_record["value"], 15, "{set_record}");
    assert_eq!(
        set_record["by"],
        administrator().id.as_str(),
        "{set_record}"
    );
    let back = vm.wait_for_record("a `limit-put-back` record", |r| {
        event(r) == "limit-put-back"
    });
    assert_eq!(back["limit"], "statement-time", "{back}");
    assert_eq!(back["by"], administrator().id.as_str(), "{back}");
    // A request after the four, so that the log has caught up with them.
    read(&vm, &alice());
    let count = |name: &str| vm.records().iter().filter(|r| event(r) == name).count();
    assert_eq!(
        (count("limit-set"), count("limit-put-back")),
        (1, 1),
        "one record for each change, none when nothing changed"
    );
    // The `delete_as` of a limit nobody set changes nothing and is not said.
    delete_as(&vm, &administrator(), "statement-rows").expect_status(200);
    read(&vm, &alice());
    assert_eq!(count("limit-put-back"), 1);
}
