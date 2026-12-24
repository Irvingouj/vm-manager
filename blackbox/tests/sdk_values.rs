//! Values round-trip with the types Drizzle declares (CONTRACT.md, "The SDK:
//! Values"): every row of the contract's table, as results, as parameters
//! (in `values(...)`, `set(...)` and `where(...)`) and through
//! `returning()`, in an own database whose TimeZone is America/St_Johns and
//! a shared database whose TimeZone is Asia/Kolkata (neither UTC).
//!
//! The fixture describes each value as it was inside the Application
//! (`fixtures/sdk/_helpers/index.ts`): `typeof`, a `BigInt`'s text, a
//! `Date`'s `toISOString()`, arrays and objects element by element. So a
//! `BigInt` beyond 2^53, a `numeric` with many digits, a timestamp with
//! microseconds, the JSON string `"123"` and JSON `null` are each shown for
//! what they were, not for what JSON makes of them.

use std::collections::BTreeMap;

use blackbox::own_database::ident;
use blackbox::people::ann;
use blackbox::scenario::{READERS, RESOURCE, WRITERS, lines};
use blackbox::sdk::{OWN_TIME_ZONE, SHARED_TIME_ZONE, Sdk, assert_entry_holds_no_parameter, d};
use serde_json::{Value, json};

/// The columns of `vals`, as the fixture's Drizzle schema names them.
const COLUMNS: [&str; 22] = [
    "id", "label", "i4", "i2", "big", "bigNum", "num", "r4", "f8", "flag", "t", "vc", "u", "ts",
    "tstz", "tsStr", "tstzStr", "d", "j", "jb", "texts", "ints",
];

/// The text the seeded and written `t` holds.
const TEXT: &str = "héllo ☃ \"quoted\" \\ back";

/// The `texts` array of the seeded and written rows: commas, quotes,
/// backslashes, braces, an empty string, a null, the word NULL, spaces.
fn texts() -> Value {
    d::strings(&[
        Some("a,b"),
        Some("q\"uote"),
        Some("back\\slash"),
        Some("{brace}"),
        Some(""),
        None,
        Some("NULL"),
        Some(" spaced "),
    ])
}

/// A row of `vals` with every column null but these.
fn row(label: &str, set: &[(&str, Value)]) -> BTreeMap<String, Value> {
    let mut row: BTreeMap<String, Value> = COLUMNS
        .iter()
        .filter(|c| **c != "id")
        .map(|c| ((*c).to_owned(), d::null()))
        .collect();
    row.insert("label".to_owned(), d::string(label));
    for (column, value) in set {
        assert!(
            row.contains_key(*column),
            "the test names an unknown column {column}"
        );
        row.insert((*column).to_owned(), value.clone());
    }
    row
}

/// The row of every type, as seeded by the migration (or the shared setup)
/// and read in a database whose `timestamptz` prints as `tstz_text`, its
/// timestamps with microseconds (`.678412`).
fn every(label: &str, tstz_text: &str, date_iso: &str) -> BTreeMap<String, Value> {
    row(
        label,
        &[
            ("i4", d::number("2147483647")),
            ("i2", d::number("-32768")),
            ("big", d::bigint("9007199254740993")),
            ("bigNum", d::number("9007199254740991")),
            (
                "num",
                d::string("12345678901234567890.012345678901234567890"),
            ),
            ("r4", d::number("1.5")),
            ("f8", d::number("3.141592653589793")),
            ("flag", d::boolean(true)),
            ("t", d::string(TEXT)),
            ("vc", d::string("varchar value")),
            ("u", d::string("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11")),
            ("ts", d::date(date_iso)),
            ("tstz", d::date(date_iso)),
            ("tsStr", d::string("2026-01-02 03:04:05.678412")),
            ("tstzStr", d::string(tstz_text)),
            ("d", d::string("2026-01-02")),
            (
                "j",
                d::object(&[
                    ("a", d::array(&[d::number("1"), d::string("x"), d::null()])),
                    ("b", d::string("123")),
                ]),
            ),
            ("jb", d::string("123")),
            ("texts", texts()),
            ("ints", d::numbers(&[Some(1), None, Some(-3)])),
        ],
    )
}

/// The seeded rows of JSON kinds and empty arrays.
fn json_rows() -> Vec<BTreeMap<String, Value>> {
    vec![
        row(
            "json-number",
            &[
                ("j", d::number("123")),
                ("jb", d::number("123")),
                ("texts", d::array(&[])),
                ("ints", d::array(&[])),
            ],
        ),
        row(
            "json-bool",
            &[("j", d::boolean(false)), ("jb", d::boolean(true))],
        ),
        row("json-null", &[]),
        row(
            "json-nested",
            &[
                (
                    "j",
                    d::array(&[d::null(), d::string("123"), d::object(&[])]),
                ),
                (
                    "jb",
                    d::object(&[
                        ("k", d::null()),
                        ("s", d::string("123")),
                        ("e", d::array(&[])),
                    ]),
                ),
            ],
        ),
    ]
}

/// Fails unless `actual` (a described row) has exactly the columns of
/// `vals`, `id` a number, and the other columns as `expected` says. Names
/// every column that differs.
fn assert_row(actual: &Value, expected: &BTreeMap<String, Value>, context: &str) {
    let entries = actual["entries"]
        .as_object()
        .unwrap_or_else(|| panic!("{context}: expected a row (an object), got {actual}"));
    let mut keys: Vec<&str> = entries.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut wanted: Vec<&str> = COLUMNS.to_vec();
    wanted.sort_unstable();
    assert_eq!(
        keys, wanted,
        "{context}: expected the row to have exactly the columns of the Drizzle schema, got {actual}"
    );
    assert_eq!(
        entries["id"]["type"], "number",
        "{context}: expected `id` (serial) as a number, got {actual}"
    );
    let differing: Vec<String> = expected
        .iter()
        .filter(|(column, want)| entries.get(column.as_str()) != Some(want))
        .map(|(column, want)| {
            format!(
                "  {column}: expected {want}\n  {}   got {}",
                " ".repeat(column.len()),
                entries.get(column.as_str()).unwrap_or(&Value::Null)
            )
        })
        .collect();
    assert!(
        differing.is_empty(),
        "{context}: these columns are not what Drizzle's types promise:\n{}",
        differing.join("\n")
    );
}

/// Fails unless `rows` (described) are these rows, in order.
fn assert_rows(rows: &Value, expected: &[BTreeMap<String, Value>], context: &str) {
    let rows = rows
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected a list of rows, got {rows}"));
    assert_eq!(
        rows.len(),
        expected.len(),
        "{context}: expected {} rows, got:\n{}",
        expected.len(),
        lines(rows)
    );
    for (index, (actual, want)) in rows.iter().zip(expected).enumerate() {
        let label = want["label"]["value"].as_str().unwrap_or_default();
        assert_row(actual, want, &format!("{context}, row {index} ({label})"));
    }
}

/// Fails unless the request has one Operation log entry per statement the
/// fixture reported, each `query` for a select and `execute` otherwise (the
/// fixture sends some together, so the order is not compared), and no
/// entry holds a parameter's value.
fn assert_entries_match_statements(sdk: &Sdk, response: &blackbox::Response, body: &Value) {
    let statements = body["statements"].as_array().cloned().unwrap_or_default();
    let entries = sdk.entries_of(response);
    let kind = |sql: &str| {
        let sql = sql.trim_start().to_ascii_lowercase();
        if sql.starts_with("select") || sql.starts_with("with") {
            "query"
        } else {
            "execute"
        }
    };
    let mut wanted: Vec<&str> = statements
        .iter()
        .map(|s| kind(s["sql"].as_str().unwrap_or_default()))
        .collect();
    let mut got: Vec<&str> = entries
        .iter()
        .map(|e| e["operation"].as_str().unwrap_or("<none>"))
        .collect();
    wanted.sort_unstable();
    got.sort_unstable();
    assert_eq!(
        got,
        wanted,
        "expected one Operation log entry per statement Drizzle sent, `query` for each select and `execute` for each other.\nstatements:\n{}entries:\n{}",
        lines(&statements),
        lines(&entries)
    );
    for entry in &entries {
        assert_eq!(
            entry["outcome"], "allowed",
            "expected every statement allowed: {entry}"
        );
        for statement in &statements {
            assert_entry_holds_no_parameter(entry, statement, "a statement of the values route");
        }
    }
}

#[test]
fn the_test_databases_are_set_to_time_zones_other_than_utc() {
    let sdk = Sdk::board();
    let own = sdk.own.superuser().value("SHOW timezone");
    assert_eq!(
        own.as_deref(),
        Some(OWN_TIME_ZONE),
        "the harness's own check: the own database's TimeZone"
    );
    let shared = sdk.scenario.db.superuser().value("SHOW timezone");
    assert_eq!(
        shared.as_deref(),
        Some(SHARED_TIME_ZONE),
        "the harness's own check: the shared database's TimeZone"
    );
}

#[test]
fn every_value_type_round_trips_through_drizzle_in_the_own_database() {
    let sdk = Sdk::board();
    let (response, body) = sdk.get_ok(
        &ann().in_groups(&[READERS, WRITERS]),
        "/values/own?as=application",
    );
    let tstz_text = "2026-01-01 23:34:05.678412-03:30";

    // Results: rows the migration put in, read in America/St_Johns.
    let mut seeded = vec![
        every("every", tstz_text, "2026-01-02T03:04:05.678Z"),
        row("nulls", &[]),
    ];
    seeded.extend(json_rows());
    assert_rows(&body["seeded"], &seeded, "the seeded rows, read");

    // Parameters in values(...), and what returning() gives: equal to what
    // was written. The Dates were written to the millisecond.
    let written = every("written", tstz_text, "2026-01-02T03:04:05.678Z");
    assert_rows(
        &body["inserted"],
        std::slice::from_ref(&written),
        "the row of every type, inserted and given back by returning()",
    );
    let empty = row(
        "written-empty",
        &[
            ("texts", d::array(&[])),
            ("ints", d::array(&[])),
            ("jb", d::array(&[])),
            ("j", d::object(&[])),
        ],
    );
    assert_rows(
        &body["emptyArrays"],
        std::slice::from_ref(&empty),
        "empty arrays and an empty JSON array and object, inserted",
    );
    let nulls = row("written-nulls", &[]);
    assert_rows(
        &body["writtenNulls"],
        std::slice::from_ref(&nulls),
        "a null in every column, inserted",
    );
    assert_rows(
        &body["readBack"],
        &[written.clone(), empty, nulls],
        "the written rows, read back with a select",
    );

    // Parameters in where(...): each value written finds the rows holding it.
    let both = json!(["every", "written"]);
    let mut expected_where: BTreeMap<&str, Value> = [
        "i4", "i2", "big", "bigNum", "num", "r4", "f8", "flag", "t", "vc", "u", "tsStr", "tstzStr",
        "d", "jb", "texts", "ints",
    ]
    .iter()
    .map(|c| (*c, both.clone()))
    .collect();
    // The seeded timestamps hold microseconds, a Date only milliseconds.
    expected_where.insert("ts", json!(["written"]));
    expected_where.insert("tstz", json!(["written"]));
    let got_where: BTreeMap<&str, Value> = body["where"]
        .as_object()
        .unwrap_or_else(|| panic!("expected `where` in {body}"))
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let differing: Vec<String> = expected_where
        .iter()
        .filter(|(k, v)| got_where.get(*k) != Some(*v))
        .map(|(k, v)| {
            format!(
                "  where {k} = <written value>: expected {v}, got {:?}",
                got_where.get(*k)
            )
        })
        .collect();
    assert!(
        differing.is_empty() && got_where.len() == expected_where.len(),
        "expected each written value, used as a parameter in where(), to find the rows that hold it (a JSON string \"123\" not the number 123, a BigInt exactly, an array element by element):\n{}\nall: {}",
        differing.join("\n"),
        body["where"]
    );

    // Parameters in set(...), and returning() of update and delete.
    let mut updated = written;
    for (column, value) in [
        ("big", d::bigint("-9223372036854775808")),
        ("bigNum", d::number("-9007199254740991")),
        ("num", d::string("-0.000000000000000000001000")),
        ("tstz", d::date("2030-06-07T08:09:10.123Z")),
        (
            "jb",
            d::array(&[
                d::string("x"),
                d::string("123"),
                d::null(),
                d::object(&[("k", d::null())]),
            ]),
        ),
        (
            "texts",
            d::strings(&[
                Some(","),
                Some("\""),
                Some("\\"),
                Some("{}"),
                Some(""),
                None,
            ]),
        ),
        ("ints", d::array(&[])),
    ] {
        updated.insert(column.to_owned(), value);
    }
    assert_rows(
        &body["updated"],
        std::slice::from_ref(&updated),
        "the row updated with set(...) and given back by returning()",
    );
    assert_rows(
        &body["deleted"],
        std::slice::from_ref(&updated),
        "the row deleted and given back by returning()",
    );

    assert_entries_match_statements(&sdk, &response, &body);
}

#[test]
fn every_value_type_reads_as_drizzle_declares_from_a_shared_database_in_another_time_zone() {
    let sdk = Sdk::board();
    // Change the database default before the first query. A fresh independent
    // connection confirms the server really would return non-ISO text.
    let db = &sdk.scenario.db;
    db.superuser().batch(&format!(
        "ALTER DATABASE {} SET DateStyle = 'SQL, DMY'",
        ident(db.name())
    ));
    assert_eq!(
        db.superuser().value("SHOW DateStyle").as_deref(),
        Some("SQL, DMY")
    );
    let (response, body) = sdk.get_ok(&ann().in_groups(&[READERS, WRITERS]), "/values/shared");
    let mut expected = vec![
        every(
            "every",
            "2026-01-02 08:34:05.678412+05:30",
            "2026-01-02T03:04:05.678Z",
        ),
        row("nulls", &[]),
    ];
    expected.extend(json_rows());
    assert_rows(
        &body["rows"],
        &expected,
        "the shared database's rows, read in Asia/Kolkata",
    );
    let only_every = json!(["every"]);
    let expected_where: BTreeMap<&str, Value> = [
        "big", "bigNum", "num", "tsStr", "tstzStr", "d", "jb", "texts", "ints", "u", "t",
    ]
    .iter()
    .map(|c| (*c, only_every.clone()))
    .collect();
    let got_where: BTreeMap<&str, Value> = body["where"]
        .as_object()
        .unwrap_or_else(|| panic!("expected `where` in {body}"))
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    assert_eq!(
        got_where, expected_where,
        "expected each value used as a parameter in where() on the shared database to find the row that holds it"
    );
    assert_entries_match_statements(&sdk, &response, &body);
    for entry in sdk.entries_of(&response) {
        assert_eq!(
            entry["resource"], "devops",
            "expected every statement on devops: {entry}"
        );
    }
}

#[test]
fn raw_queries_use_iso_output_and_keep_the_shared_databases_input_order_and_zone() {
    let s = blackbox::scenario::Scenario::start();
    s.db.superuser().batch(&format!(
        "ALTER DATABASE {db} SET DateStyle = 'SQL, DMY';
         ALTER DATABASE {db} SET TimeZone = '{SHARED_TIME_ZONE}'",
        db = ident(s.db.name())
    ));
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "read");
    s.install("dates", "query.js", &[(RESOURCE, "read")]);
    let (_, answer) = s.query(
        &ann().in_groups(&[READERS]),
        "dates",
        &json!({"resource": RESOURCE, "sql":
          "select date '02/01/2026' as day, timestamptz '2026-01-02 03:04:05+00' as moment"}),
    );
    blackbox::scenario::assert_rows(
        &answer,
        &["day", "moment"],
        &json!([["2026-01-02", "2026-01-02 08:34:05+05:30"]]),
        "raw query in SQL, DMY and Asia/Kolkata",
    );
}

#[test]
fn relational_queries_preserve_exact_numbers_and_leave_json_types_alone() {
    let sdk = Sdk::board();
    let (response, body) = sdk.get_ok(&ann().in_groups(&[READERS]), "/values/costs");
    let cost = d::object(&[
        ("units", d::bigint("9007199254740993")),
        ("price", d::string("12345678901234567890.012345678900")),
        (
            "metadata",
            d::object(&[("units", d::number("123")), ("price", d::string("123"))]),
        ),
    ]);
    assert_eq!(
        body["rows"],
        json!([
            d::object(&[
                ("name", d::string("Platform")),
                ("costs", d::array(&[cost]))
            ]),
            d::object(&[("name", d::string("Payments")), ("costs", d::array(&[]))]),
        ])
    );
    assert_entries_match_statements(&sdk, &response, &body);
}

#[test]
fn timestamp_and_bigint_arrays_keep_null_elements_between_typed_values() {
    let sdk = Sdk::board();
    let (response, body) = sdk.get_ok(&ann(), "/values/samples");
    let row = d::object(&[
        (
            "counts",
            d::array(&[d::bigint("9007199254740993"), d::null(), d::bigint("-42")]),
        ),
        (
            "times",
            d::array(&[
                d::date("2026-01-02T03:04:05.678Z"),
                d::null(),
                d::date("2030-06-07T08:09:10.123Z"),
            ]),
        ),
    ]);
    assert_eq!(body["seeded"], json!([row]));
    assert_eq!(body["inserted"], json!([row]));
    assert_eq!(body["updated"], json!([row, row]));
    assert_entries_match_statements(&sdk, &response, &body);
}

fn assert_date_or_unreadable(actual: &Value, instant: Option<&str>, context: &str) {
    if let Some(iso) = instant
        && actual == &d::date(iso)
    {
        return;
    }
    assert!(
        actual["caught"]["isOperationFailed"] == true
            && actual["caught"]["errorCode"] == "unreadable",
        "{context}: expected {instant:?} or PlatformError unreadable, got {actual}"
    );
}

#[test]
fn seconds_in_a_historical_time_zone_offset_are_never_rounded_away() {
    let sdk = Sdk::board();
    let (_, body) = sdk.get_ok(&ann().in_groups(&[READERS]), "/values/moments?label=offset");
    assert_eq!(body["text"]["tz"], "1900-01-02 05:21:10.123456+05:21:10");
    assert_date_or_unreadable(
        &body["dates"]["tz"],
        Some("1900-01-02T00:00:00.123Z"),
        "offset",
    );
}

#[test]
fn bc_dates_keep_the_era_or_fail_loudly() {
    let sdk = Sdk::board();
    let (_, body) = sdk.get_ok(&ann().in_groups(&[READERS]), "/values/moments?label=bc");
    assert_eq!(
        body["text"],
        json!({
            "d": "0002-01-02 BC",
            "ts": "0002-01-02 03:04:05.678 BC",
            "tz": "0002-01-02 05:53:28.123+05:53:28 BC",
        })
    );
    // ISO year zero is 1 BC.
    for (column, instant) in [
        ("d", "-000001-01-02T00:00:00.000Z"),
        ("ts", "-000001-01-02T03:04:05.678Z"),
        ("tz", "-000001-01-02T00:00:00.123Z"),
    ] {
        assert_date_or_unreadable(&body["dates"][column], Some(instant), column);
    }
}

#[test]
fn infinite_dates_are_text_or_unreadable() {
    let sdk = Sdk::board();
    for label in ["infinity", "-infinity"] {
        let (_, body) = sdk.get_ok(
            &ann().in_groups(&[READERS]),
            &format!("/values/moments?label={label}"),
        );
        for column in ["d", "ts", "tz"] {
            assert_eq!(body["text"][column], label);
            assert_date_or_unreadable(&body["dates"][column], None, column);
        }
    }
}
