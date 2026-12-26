//! A bundle that does not load is refused with `422`, nothing changed
//! (CONTRACT.md, "A Version is made only of a bundle that loads: The
//! refusal"): each reason of the table with exactly its members; no Version
//! recorded and no number used up, the Version that was serving goes on
//! serving; for a first Version no own database is made and no migration
//! applied.
//!
//! Red now: every bundle is a Version (`201`).

use blackbox::Vm;
use blackbox::api::{assert_served_by, marked_bundle, state_of};
use blackbox::load::assert_refused;
use blackbox::own_database::{Migration, Own, version_body_with_migrations};
use blackbox::people::{alice, bob};
use serde_json::Value;

/// Each bundle that does not load, with its reason.
fn cases() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("not JavaScript", "this is not JavaScript {".to_owned(), "load-syntax-error"),
        (
            "an export default",
            "export default { fetch() { return new Response('a module'); } };".to_owned(),
            "load-syntax-error",
        ),
        ("the empty bundle", String::new(), "load-no-handler"),
        ("only a comment", "// nothing but a comment\n".to_owned(), "load-no-handler"),
        ("a default with no fetch", "globalThis.default = {};".to_owned(), "load-no-handler"),
        (
            "a fetch that is no function",
            "globalThis.default = { fetch: 1 };".to_owned(),
            "load-no-handler",
        ),
        ("a named throw", NAMED_THROW.to_owned(), "load-threw"),
        (
            "a getter of default that throws",
            "Object.defineProperty(globalThis, \"default\", { get() { throw new Error(\"GETTER-BOOM\"); } });".to_owned(),
            "load-threw",
        ),
        ("WebSocket", "new WebSocket(\"wss://x\");\n".to_owned(), "load-not-defined"),
        ("localStorage", "localStorage.getItem(\"a\");\n".to_owned(), "load-not-defined"),
        (
            "a misspelt own name",
            "const handler = { fetch() { return new Response('x'); } };\nglobalThis.default = handlr;\n".to_owned(),
            "load-not-defined",
        ),
    ]
}

/// A throw at line 3 from a named function; its error is made by
/// `new Error` (the column [`column_of`] finds).
const NAMED_THROW: &str = "// line 1\nfunction throwsInTheNamedFunction() {\n  throw new Error(\"LOAD-BOOM-77\");\n}\nthrowsInTheNamedFunction();\n";

/// The column (from 1, in characters) at which `needle` first stands on
/// line `line` (from 1) of `text`.
fn column_of(text: &str, line: usize, needle: &str) -> u64 {
    let Some(on) = text.lines().nth(line - 1) else {
        panic!("the harness's own check: no line {line} in {text:?}");
    };
    let Some((before, _)) = on.split_once(needle) else {
        panic!("the harness's own check: no {needle:?} on line {line}: {on:?}");
    };
    u64::try_from(before.chars().count() + 1).unwrap()
}

fn vm() -> Vm {
    Vm::with_stand_in(&[])
}

#[test]
fn each_reason_is_422_with_its_members_and_nothing_changes() {
    let vm = vm();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_with_bundle("board", &marked_bundle("kept"));
    api.share_with_everyone("board");
    let before = state_of(&api, "board");
    let mut failed = Vec::new();
    for (what, bundle, reason) in cases() {
        let answer = api.send_bundle_verified("board", &bundle);
        if answer.status != 422 || answer.json()["error"]["reason"] != reason {
            failed.push(format!(
                "{what}: expected `422` `{reason}`, got\n{}",
                answer.describe()
            ));
            continue;
        }
        let error = assert_refused(&answer, reason);
        match what {
            "a named throw" => {
                let text = error["error"].as_str().unwrap_or_default();
                assert!(
                    text.contains("LOAD-BOOM-77") && text.contains("throwsInTheNamedFunction"),
                    "{what}: the message and the function's name in `error`: {error}"
                );
                // "for a thrown error the first frame of its stack that is
                // in the bundle": where the error was made, `new Error`.
                let column = column_of(NAMED_THROW, 3, "new Error");
                assert_eq!(
                    (error["line"].as_u64(), error["column"].as_u64()),
                    (Some(3), Some(column)),
                    "{what}: {error}"
                );
            }
            "WebSocket" | "localStorage" => {
                assert_eq!(error["name"], what, "{what}: {error}");
                assert_eq!(error["line"], 1, "{what}: {error}");
            }
            "a misspelt own name" => {
                assert_eq!(error["name"], "handlr", "{what}: {error}");
                assert_eq!(error["line"], 2, "{what}: {error}");
            }
            "a getter of default that throws" => {
                assert!(
                    error["error"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("GETTER-BOOM"),
                    "{error}"
                );
            }
            _ => {}
        }
        assert_eq!(state_of(&api, "board"), before, "{what}: nothing changed");
        assert_served_by(
            &vm,
            &vm.get_as(&bob().in_groups(&["staff"]), "board", "/"),
            "board",
            "kept",
            1,
        );
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    let next = api.send_bundle_verified("board", &marked_bundle("next"));
    next.expect_status(201);
    assert_eq!(next.json()["number"], 2, "no number used up");
}

#[test]
fn a_top_level_that_never_ends_is_load_not_finished_at_the_cpu_limit() {
    // Worst case while red: `201` at once. Once built: the load is ended at
    // the CPU limit, 2 s, within the request's 30 s.
    let vm = vm();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_with_bundle("board", &marked_bundle("kept"));
    let before = state_of(&api, "board");
    let answer = api.send_bundle_verified("board", "for (;;) {}\n");
    let error = assert_refused(&answer, "load-not-finished");
    assert_eq!(error["limit"], "cpu", "{error}");
    assert_eq!(state_of(&api, "board"), before, "nothing changed");
}

#[test]
fn a_first_version_that_does_not_load_makes_no_own_database_and_applies_no_migration() {
    let own = Own::start();
    own.create("fresh");
    let migration = Migration::new("0000_first", &["CREATE TABLE \"kept\" (\"id\" integer);"]);
    let refused = own.send_body_verified(
        "fresh",
        &version_body_with_migrations(NAMED_THROW, &[], std::slice::from_ref(&migration)),
    );
    assert_refused(&refused, "load-threw");
    assert!(
        own.find_own_database("fresh").is_none(),
        "no own database made"
    );
    assert_eq!(own.api().versions("fresh"), Vec::<Value>::new());
    own.send_ok("fresh", std::slice::from_ref(&migration));
    let db = own.own_database("fresh");
    assert_eq!(
        blackbox::out_of_reach::record_of_migrations(&db).len(),
        1,
        "applied once, by the Version that loaded"
    );
}

/// Red now for 257 (the name is given whatever its length): `name` is the
/// name when the message gives it and it is at most 256 bytes, null
/// otherwise.
#[test]
fn a_name_longer_than_256_bytes_is_null_and_one_of_256_is_given() {
    let vm = vm();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    for (length, expected) in [(256, Value::from("x".repeat(256))), (257, Value::Null)] {
        let bundle =
            format!("throw new ReferenceError(\"x\".repeat({length}) + \" is not defined\");\n");
        let error = assert_refused(
            &api.send_bundle_verified("board", &bundle),
            "load-not-defined",
        );
        assert_eq!(error["name"], expected, "a name of {length} bytes: {error}");
    }
}

/// A bundle of one line that throws at its top level: `line` 1, `column`
/// where `new Error` stands in the bundle, and the frame in `error` says
/// the same column (the bundle's, not the wrapped script's: "and so are the
/// columns of a frame on the bundle's first line").
#[test]
fn a_one_line_bundle_that_throws_says_the_bundle_s_column_in_column_and_in_the_frame() {
    let vm = vm();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    let bundle = "const n = 1; throw new Error(\"ONE-LINE-TOP\");";
    let error = assert_refused(&api.send_bundle_verified("board", bundle), "load-threw");
    let column = column_of(bundle, 1, "new Error");
    assert_eq!(error["line"], 1, "{error}");
    assert_eq!(error["column"], column, "{error}");
    // Every frame in the bundle, the throw's at its column; the platform's
    // wrapper, if in the stack, says `platform code`.
    blackbox::load::assert_frames_in_bundle(
        error["error"].as_str().unwrap_or_default(),
        bundle,
        1,
        usize::try_from(column).unwrap(),
    );
}
