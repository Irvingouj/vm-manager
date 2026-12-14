use super::*;
use crate::log::{Severity, pin};
use crate::registry::Named as Kept;

fn entry(named: Kept, name: Option<&str>) -> Entry {
    Entry {
        named,
        name: name.map(str::to_owned),
        email: Some("e@x".into()),
        group_name: None,
        added_by: "u1".into(),
        added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
    }
}

#[test]
fn the_records_are_written_as_the_by_name_code_wrote_them() {
    let added = [
        entry(Kept::User("u2".into()), Some("Ann")),
        entry(Kept::Group("g".into()), None),
    ];
    let removed = [entry(Kept::Everyone, None)];
    let notes = crate::registry::ApplicationName::from("notes");
    let what = || ListChange {
        application: &notes,
        by: "u1",
        added: added.iter().map(KeptView::of).collect(),
        removed: removed.iter().map(KeptView::of).collect(),
    };
    let body = r#""added":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","user":"u2"},{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","group":"g","source":"directory"}],"application":"notes","by":"u1""#;
    let tail = r#""removed":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","everyone":true}],"time_ms":0}"#;
    pin(
        &ContributorsChanged { what: what() },
        Severity::Info,
        &format!(r#"{{{body},"event":"contributors-changed",{tail}"#),
    );
    pin(
        &SharingChanged { what: what() },
        Severity::Info,
        &format!(r#"{{{body},"event":"sharing-changed",{tail}"#),
    );
    pin(
        &OwnDatabaseFailed {
            application: "notes",
            step: "creating",
            code: None,
        },
        Severity::Error,
        r#"{"application":"notes","code":null,"event":"own-database-failed","step":"creating","time_ms":0}"#,
    );
    pin(
        &OwnDatabaseFailed {
            application: "notes",
            step: "creating",
            code: Some("42501"),
        },
        Severity::Error,
        r#"{"application":"notes","code":"42501","event":"own-database-failed","step":"creating","time_ms":0}"#,
    );
    pin(
        &VersionWentBack {
            application: "notes",
            user: "u1",
            from: 3,
            to: 2,
        },
        Severity::Info,
        r#"{"application":"notes","event":"went-back","from":3,"time_ms":0,"to":2,"user":"u1"}"#,
    );
}
