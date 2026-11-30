//! What only the tool writes of JSON, and what it reads of its own output
//! (ADR 0029).
//!
//! An ending's JSON is the API's refusal envelope (`crate::answer::ErrorBody`)
//! with extras of the command's own: what a command adds beside `reason` and
//! `message` (a list of files, a step, the errors of a build) is a type for
//! each reason here, or in the module that knows it. What a reader of the
//! tool's own output takes whole ([`Report`]) keeps those extras as [`Rest`].

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Done;
use crate::answer::{ErrorBody, ErrorWords};
use crate::open::{Open, OpenError};

/// The members of a report that a reader of it does not name: the command's
/// own, passed through as they are.
pub(super) type Rest = BTreeMap<String, Open>;

/// An ending's JSON read back to be amended: like [`Report`], but a
/// `message` that was not there stays not there.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Amendable {
    pub error: AmendableError,
    #[serde(flatten)]
    pub report: Rest,
}

/// The `error` of an [`Amendable`].
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct AmendableError {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(flatten)]
    pub extras: Rest,
}

/// What a command that ended with an error prints with `--json`: its
/// `error`, and, for a command whose report is more than the error (a
/// check), the report's other members beside it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Report {
    pub error: ErrorWords<Rest>,
    #[serde(flatten)]
    pub report: Rest,
}

/// What a command that ended with an error prints: `message` in words
/// (`text`, with its line end), and with `--json` the error envelope with
/// the `extras` the reason carries.
pub(super) fn error_done(
    reason: &str,
    message: &str,
    extras: impl Serialize,
    text: String,
) -> Result<Done, OpenError> {
    // The reason and the message are copied into the envelope: once, at the
    // end of a command.
    Done::of(
        &ErrorBody {
            error: ErrorWords {
                reason: reason.to_owned(),
                message: message.to_owned(),
                extras,
            },
        },
        text,
    )
}

/// `uncommitted-changes`: the files that stop a deploy, as many as are
/// named, and how many more there are.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct UncommittedChanges<'a> {
    pub files: Vec<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<usize>,
}

/// `build-failed`: what the bundler said, passed through (its own shape,
/// the other end of the child process's protocol).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct BuildFailed {
    pub errors: Vec<Open>,
}

/// One thing a migration destroys, as `destroys` lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "lowercase")]
pub(super) enum Destroys {
    Table {
        table: String,
    },
    Column {
        table: String,
        column: String,
    },
    /// `from` is null when the last snapshot does not have the column.
    Type {
        table: String,
        column: String,
        from: Option<String>,
        to: String,
    },
    Schema {
        schema: String,
    },
    Rows {
        table: String,
    },
}

/// `data-loss` of `vibe generate`: everything the migration destroys, and
/// the statements that do.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct DataLoss<'a> {
    pub destroys: Vec<Destroys>,
    pub statements: Vec<Cow<'a, str>>,
}

/// `data-loss` of `vibe deploy`: for each migration the Version adds that
/// destroys data, what it destroys.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct DataLossMigrations<'a> {
    pub migrations: Vec<MigrationLoss<'a>>,
}

/// A migration of a deploy that destroys data.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct MigrationLoss<'a> {
    pub migration: Cow<'a, str>,
    pub destroys: Vec<Destroys>,
    pub statements: Vec<Cow<'a, str>>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        BuildFailed, DataLoss, DataLossMigrations, Destroys, MigrationLoss, Report, Rest,
        UncommittedChanges, error_done,
    };
    use crate::answer::ErrorWords;
    use crate::open::Open;

    fn wire_of(done: &super::Done) -> serde_json::Value {
        serde_json::to_value(&done.json).expect("a report is written")
    }

    #[test]
    fn a_report_keeps_its_error_extras_and_its_other_members() {
        let wire = json!({
            "error": {"reason": "check-failed", "message": "m", "files": ["a"], "more": 2},
            "problems": [{"check": "types"}],
        });
        let report: Report = serde_json::from_value(wire.clone()).expect("a report");
        assert_eq!(
            (report.error.reason.as_str(), report.error.message.as_str()),
            ("check-failed", "m")
        );
        assert_eq!(report.error.extras.len(), 2);
        assert_eq!(report.report.len(), 1);
        assert_eq!(serde_json::to_value(&report).expect("written"), wire);
    }

    #[test]
    fn a_report_without_an_error_is_not_one() {
        assert!(serde_json::from_value::<Report>(json!({"problems": []})).is_err());
    }

    #[test]
    fn an_error_alone_has_no_other_members() {
        let report = Report {
            error: ErrorWords {
                reason: "x".to_owned(),
                message: "m".to_owned(),
                extras: Rest::from([(
                    "created".to_owned(),
                    Open::from_typed(&true).expect("written"),
                )]),
            },
            report: Rest::new(),
        };
        assert_eq!(
            serde_json::to_value(&report).expect("written"),
            json!({"error": {"reason": "x", "message": "m", "created": true}})
        );
    }

    #[test]
    fn uncommitted_changes_name_the_files_and_how_many_more() {
        let done = error_done(
            "uncommitted-changes",
            "m",
            UncommittedChanges {
                files: vec!["a.ts".into()],
                more: Some(3),
            },
            "m\n".to_owned(),
        )
        .expect("written");
        let wire = wire_of(&done);
        assert_eq!(
            wire,
            json!({"error": {"reason": "uncommitted-changes", "message": "m",
                "files": ["a.ts"], "more": 3}})
        );
        let read: Report = serde_json::from_value(wire).expect("a report");
        let extras: UncommittedChanges = Open::from_typed(&read.error.extras)
            .expect("written")
            .to()
            .expect("read");
        assert_eq!(extras.more, Some(3));
        let none = error_done(
            "uncommitted-changes",
            "m",
            UncommittedChanges {
                files: vec![],
                more: None,
            },
            String::new(),
        )
        .expect("written");
        assert_eq!(
            wire_of(&none),
            json!({"error": {"reason": "uncommitted-changes", "message": "m", "files": []}})
        );
    }

    #[test]
    fn build_failed_passes_the_bundlers_errors_through() {
        let done = error_done(
            "build-failed",
            "m",
            BuildFailed {
                errors: vec![Open::from(json!({"text": "x"}))],
            },
            String::new(),
        )
        .expect("written");
        let wire = wire_of(&done);
        assert_eq!(
            wire,
            json!({"error": {"reason": "build-failed", "message": "m", "errors": [{"text": "x"}]}})
        );
        let read: Report = serde_json::from_value(wire).expect("a report");
        let extras: BuildFailed = Open::from_typed(&read.error.extras)
            .expect("written")
            .to()
            .expect("read");
        assert_eq!(extras.errors.len(), 1);
    }

    /// The words written, as text, member by member.
    #[test]
    fn data_loss_is_written_as_this_literal() {
        let destroys = vec![
            Destroys::Table { table: "t".into() },
            Destroys::Type {
                table: "s.t".into(),
                column: "c".into(),
                from: Some("int".into()),
                to: "text".into(),
            },
        ];
        let loss = DataLoss {
            destroys: destroys.clone(),
            statements: vec!["DROP TABLE t".into()],
        };
        assert_eq!(
            serde_json::to_string(&loss).expect("written"),
            r#"{"destroys":[{"what":"table","table":"t"},{"what":"type","table":"s.t","column":"c","from":"int","to":"text"}],"statements":["DROP TABLE t"]}"#
        );
        let one = MigrationLoss {
            migration: "0002_x".into(),
            destroys,
            statements: vec!["DROP TABLE t".into()],
        };
        assert_eq!(
            serde_json::to_string(&one).expect("written"),
            r#"{"migration":"0002_x","destroys":[{"what":"table","table":"t"},{"what":"type","table":"s.t","column":"c","from":"int","to":"text"}],"statements":["DROP TABLE t"]}"#
        );
        assert_eq!(
            serde_json::to_string(&DataLossMigrations {
                migrations: vec![one]
            })
            .expect("written"),
            r#"{"migrations":[{"migration":"0002_x","destroys":[{"what":"table","table":"t"},{"what":"type","table":"s.t","column":"c","from":"int","to":"text"}],"statements":["DROP TABLE t"]}]}"#
        );
    }

    #[test]
    fn what_a_migration_destroys_says_what_it_is() {
        let destroys = vec![
            Destroys::Table { table: "t".into() },
            Destroys::Column {
                table: "s.t".into(),
                column: "c".into(),
            },
            Destroys::Type {
                table: "s.t".into(),
                column: "c".into(),
                from: None,
                to: "int".into(),
            },
            Destroys::Schema { schema: "s".into() },
            Destroys::Rows { table: "t".into() },
        ];
        assert_eq!(
            serde_json::to_value(&destroys).expect("written"),
            json!([
                {"what": "table", "table": "t"},
                {"what": "column", "table": "s.t", "column": "c"},
                {"what": "type", "table": "s.t", "column": "c", "from": null, "to": "int"},
                {"what": "schema", "schema": "s"},
                {"what": "rows", "table": "t"},
            ])
        );
        let loss = DataLoss {
            destroys: destroys.clone(),
            statements: vec!["DROP TABLE t".into()],
        };
        let wire = serde_json::to_value(&loss).expect("written");
        assert_eq!(
            serde_json::from_value::<DataLoss>(wire).expect("read"),
            loss
        );
        let migrations = DataLossMigrations {
            migrations: vec![MigrationLoss {
                migration: "0002_x".into(),
                destroys,
                statements: vec![],
            }],
        };
        let wire = serde_json::to_value(&migrations).expect("written");
        assert_eq!(wire["migrations"][0]["migration"], "0002_x");
        assert_eq!(
            serde_json::from_value::<DataLossMigrations>(wire).expect("read"),
            migrations
        );
    }
}
