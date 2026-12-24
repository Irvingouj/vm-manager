//! The same stored legacy key has two possible origins. Preserve both in
//! table reads and match neither by a subset of its columns.

use blackbox::changed_outside::stop;
use blackbox::history::{APP, history, send_later_ok};
use blackbox::history_earlier::{CURRENT_FORM, FORM_FOUR, assert_form, id_of, with_programs};
use blackbox::history_reading::{public, read_ok, write};
use blackbox::history_structure::answered_ids;
use blackbox::own_database::{Migration, Own};
use blackbox::people::alice;
use serde_json::{Value, json};

#[test]
fn form_four_included_payload_is_preserved_without_guessing_a_shorter_key() {
    legacy(
        "form_four_included_payload_is_preserved_without_guessing_a_shorter_key",
        "ALTER TABLE items ADD PRIMARY KEY (id) INCLUDE (v);",
    );
}

#[test]
fn form_four_composite_key_is_preserved_when_v_becomes_payload() {
    legacy(
        "form_four_composite_key_is_preserved_when_v_becomes_payload",
        "ALTER TABLE items ADD PRIMARY KEY (id,v);",
    );
}

fn legacy(test: &str, definition: &str) {
    with_programs(test, &FORM_FOUR, |programs| {
        let earlier = Own::start();
        let mut sent = vec![Migration::new(
            "0000_items",
            &["CREATE TABLE items (id int PRIMARY KEY, v int NOT NULL, spare int);"],
        )];
        let db = earlier.install(APP, &sent);
        earlier.api().share_with_everyone(APP);
        assert_form(&db, 4);
        write(
            &earlier,
            APP,
            &alice(),
            "user",
            "INSERT INTO items(id,v) VALUES (1,10)",
        );
        let drop_key = "ALTER TABLE items DROP CONSTRAINT items_pkey;";
        send_later_ok(
            &earlier,
            &mut sent,
            &[Migration::new("0001_legacy", &[drop_key, definition])],
        );
        let request = write(
            &earlier,
            APP,
            &alice(),
            "user",
            "UPDATE items SET v=11 WHERE id=1",
        );
        send_later_ok(
            &earlier,
            &mut sent,
            &[Migration::new(
                "0002_covering",
                &[
                    drop_key,
                    "ALTER TABLE items ADD PRIMARY KEY (id) INCLUDE (v);",
                    "ALTER TABLE items DROP COLUMN spare;",
                ],
            )],
        );
        let before = history(&db);
        assert_eq!(before.len(), 3);
        assert_eq!(before[0]["key"], json!({"id":1}));
        assert_eq!(before[1]["key"], json!({"id":1,"v":10}));
        assert_eq!(before[1]["request"], request);
        assert_eq!(before[2]["kind"], "structure");
        let exact = id_of(&before[0]);
        let ambiguous = id_of(&before[1]);
        let structure = id_of(&before[2]);
        let stopped = stop(earlier);
        programs.use_current();
        let current = stopped.start();
        assert_form(&db, CURRENT_FORM);
        assert_eq!(history(&db), before);
        let lookup =
            |args: Value| read_ok(&current, APP, &alice(), &public("user", "items", &args)).1;
        let all = lookup(json!({}));
        assert_eq!(answered_ids(&all), [structure, ambiguous, exact]);
        assert_eq!(all[1]["request"], request);
        assert_eq!(all[1]["key"], json!({"id":1,"v":10}));
        assert_eq!(all[1]["old"], json!([1, 10]));
        assert_eq!(all[1]["new"], json!([1, 11]));
        let ids = |args| answered_ids(&lookup(args));
        let by_id = ids(json!({"key":{"id":1}}));
        let by_both = ids(json!({"key":{"id":1,"v":10}}));

        write(
            &current,
            APP,
            &alice(),
            "user",
            "UPDATE items SET v=12 WHERE id=1",
        );
        let after = history(&db);
        assert_eq!(after.len(), 4);
        assert_eq!(&after[..3], before);
        let newest = id_of(&after[3]);
        assert_eq!(lookup(json!({}))[1..], all);
        assert_eq!(
            json!({
                "legacy_by_id": by_id,
                "legacy_by_both": by_both,
                "mixed": ids(json!({"key":{"id":"1"}})),
                "first_page": ids(json!({"key":{"id":1},"limit":2})),
                "before_newest": ids(json!({"key":{"id":1},"before":newest.to_string(),"limit":1})),
                "before_structure": ids(json!({"key":{"id":1},"before":structure.to_string(),"limit":1})),
                "before_oldest": ids(json!({"key":{"id":1},"before":exact.to_string()})),
            }),
            json!({
                "legacy_by_id": [structure,exact],
                "legacy_by_both": [structure],
                "mixed": [newest,structure,exact],
                "first_page": [newest,structure],
                "before_newest": [structure],
                "before_structure": [exact],
                "before_oldest": [],
            })
        );
        assert_eq!(after[3]["key"], json!({"id":1}));
    });
}
