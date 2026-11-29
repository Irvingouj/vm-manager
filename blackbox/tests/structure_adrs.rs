//! The decision records (`docs/adr/`) are numbered without a gap and
//! without two of one number, and each says its status in its first lines:
//! `accepted`, `proposed`, or `superseded by NNNN` naming a record that
//! exists. Two efforts that each add "the next" record are told apart here
//! and not by a reader who finds two of them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[test]
fn the_decision_records_are_numbered_once_each_and_say_their_status() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("docs/adr");
    let mut by_number: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut statuses = Vec::new();
    for entry in fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let number = name
            .split_once('-')
            .filter(|_| name.ends_with(".md"))
            .and_then(|(number, _)| (number.len() == 4).then(|| number.parse::<u32>().ok())?)
            .unwrap_or_else(|| {
                panic!("docs/adr/{name}: expected a name `NNNN-what-is-decided.md`")
            });
        by_number.entry(number).or_default().push(name.clone());

        let text = fs::read_to_string(&path).unwrap();
        let mut lines = text.lines();
        let status = (lines.next() == Some("---"))
            .then(|| lines.next())
            .flatten()
            .and_then(|line| line.strip_prefix("status: "))
            .unwrap_or_else(|| {
                panic!("docs/adr/{name}: expected to begin with `---` and a line `status: ...`")
            });
        statuses.push((name, status.to_owned()));
    }

    let twice: Vec<_> = by_number.values().filter(|names| names.len() > 1).collect();
    assert!(
        twice.is_empty(),
        "two decision records have one number: {twice:?}. The later one takes the next free number."
    );
    let numbers: Vec<u32> = by_number.keys().copied().collect();
    let expected: Vec<u32> = (1..=u32::try_from(numbers.len()).unwrap()).collect();
    assert_eq!(
        numbers, expected,
        "the decision records are not numbered 0001 onwards without a gap"
    );

    for (name, status) in statuses {
        let known = status.starts_with("accepted")
            || status.starts_with("proposed")
            || status
                .strip_prefix("superseded by ")
                .and_then(|number| number.parse::<u32>().ok())
                .is_some_and(|number| by_number.contains_key(&number));
        assert!(
            known,
            "docs/adr/{name}: its status is {status:?}; expected `accepted`, `proposed`, or \
             `superseded by NNNN` naming a record that exists"
        );
    }
}
