//! Reading the Change history: key equality, paging, schema and table identity.
use blackbox::own_database::ident;
use blackbox::people::alice;
use blackbox::sdk::{d, node};
use blackbox::sdk_history::{
    HistoryCall, assert_nothing_sent, assert_one_history_entry, assert_type_error, caught_of,
    changes_of, chronicle, encode, id_of,
};
use serde_json::json;

#[test]
fn only_own_tables_compile_on_both_handles() {
    let result = node(&["blackbox/sdk-types/run.mjs", "history-", "/chronicle"]);
    assert_eq!(result.code, Some(0), "{}", result.describe());
}

#[test]
fn equivalent_keys_find_exactly_the_target_change() {
    let sdk = chronicle();
    let user = alice();
    // Keep JSON member order and decimal spelling intact on the way to JS.
    for (table, stored, equivalent) in [
        (
            "instants",
            "2026-05-01T10:20:30.120Z",
            "2026-05-01T12:20:30.12+02:00",
        ),
        (
            "amounts",
            r#""9007199254740993.5000""#,
            r#""09007199254740993.5""#,
        ),
        (
            "tokens",
            r#""7abc1234-0000-4000-8000-000000000001""#,
            r#""7ABC1234-0000-4000-8000-000000000001""#,
        ),
        ("vectors", r#"["1.00","2.50"]"#, r#"["01","2.500"]"#),
        (
            "documents",
            r#"{"a":1,"b":[2,null]}"#,
            r#"{"b":[2,null],"a":1}"#,
        ),
    ] {
        let (_, all) = HistoryCall::of(table).changes(&sdk, &user, table);
        assert!(
            all.iter()
                .any(|change| change["new"]["entries"]["label"] == d::string("other"))
        );
        let target = all
            .iter()
            .find(|change| change["new"]["entries"]["label"] == d::string("target"))
            .unwrap();
        let read = |value: &str| {
            let query = if table == "instants" {
                format!("instant={}", encode(value))
            } else {
                format!("key={}", encode(&format!(r#"{{"id":{value}}}"#)))
            };
            sdk.get_ok(&user, &format!("/history?table={table}&{query}"))
        };
        let answers = [read(stored), read(equivalent)];
        for (response, body) in &answers {
            let changes = changes_of(body, table);
            assert_eq!(
                changes,
                std::slice::from_ref(target),
                "{table}: stored {}, equivalent {}",
                answers[0].1,
                answers[1].1
            );
            assert_one_history_entry(&sdk, response, &user, "user", 1, &[], table);
        }
    }
}

#[test]
fn jsonb_scalar_keys_are_distinct_from_strings_with_the_same_spelling() {
    let sdk = chronicle();
    let user = alice();
    let documents = HistoryCall::of("documents");
    let (_, all) = documents.changes(&sdk, &user, "all documents");
    let mut mismatches = Vec::new();
    for (key, label) in [
        (json!(null), "json-null"),
        (json!("null"), "string-null"),
        (json!(7), "number-seven"),
        (json!("7"), "string-seven"),
        (json!(true), "boolean-true"),
        (json!("true"), "string-true"),
        (json!(false), "boolean-false"),
        (json!("false"), "string-false"),
    ] {
        let target = all
            .iter()
            .find(|change| change["new"]["entries"]["label"] == d::string(label))
            .unwrap_or_else(|| panic!("missing fixture row for {label}"));
        // JSON null is the value of the id column. The key itself is an object.
        let (response, body) = documents.clone().key(json!({"id":key})).send(&sdk, &user);
        if body["changes"] != json!([target]) {
            mismatches.push(format!("id {key}: expected only {label}, got {body}"));
            continue;
        }
        assert_one_history_entry(&sdk, &response, &user, "user", 1, &[], label);
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn before_beyond_the_latest_includes_the_latest() {
    let sdk = chronicle();
    let user = alice();
    let call = HistoryCall::of("labels");
    let (_, latest) = call.changes(&sdk, &user, "last insert of the final migration");
    assert_eq!(latest.len(), 1);
    let id = id_of(&latest[0]);
    for upper in [id + 1, 1_u128 << 63] {
        let (_, page) = HistoryCall::of("labels")
            .options(json!({"before":upper.to_string()}))
            .changes(&sdk, &user, "beyond the latest");
        assert_eq!(page, latest);
    }
    let (_, older) =
        call.options(json!({"before":id.to_string()}))
            .changes(&sdk, &user, "exclusive");
    assert!(older.is_empty());
}

#[test]
fn unqualified_select_reaches_archive_but_history_defaults_to_public() {
    let sdk = chronicle();
    sdk.own.instance().batch(&format!(
        "ALTER ROLE {} SET search_path = archive, public",
        ident(&sdk.own.runtime)
    ));
    let user = alice();
    let (_, selected) = sdk.get_ok(&user, "/first-label");
    assert_eq!(selected, json!([{"id":1,"label":"archive"}]));
    for (table, schema) in [("archivedLabels", "archive"), ("labels", "public")] {
        let (response, changes) = HistoryCall::of(table)
            .key(json!({"id":1}))
            .changes(&sdk, &user, table);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["new"]["entries"]["label"], d::string(schema));
        let entry = assert_one_history_entry(&sdk, &response, &user, "user", 1, &[], table);
        assert_eq!(
            entry["statement"],
            format!(r#"history "{schema}"."labels""#)
        );
    }
}

#[test]
fn shared_table_is_rejected_before_the_host() {
    check_table_identity("incidents");
}

#[test]
fn separately_declared_copy_is_rejected_before_the_host() {
    check_table_identity("lookalike");
}

fn check_table_identity(table: &str) {
    let sdk = chronicle();
    let user = alice();
    for actor in ["user", "application"] {
        let read = |name| {
            HistoryCall::of(name)
                .as_actor(actor)
                .key(json!({"id":1}))
                .send(&sdk, &user)
        };
        let (control, valid) = read("labels");
        assert_eq!(changes_of(&valid, actor).len(), 1);
        assert_one_history_entry(&sdk, &control, &user, actor, 1, &[], actor);
        let (response, body) = read(table);
        assert_type_error(caught_of(&body, table), &[], table);
        assert_nothing_sent(&sdk, &response, table);
    }
}
