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
use crate::api::wire::{DisabledView, EntryView};
use crate::calendar::Timestamp;
use crate::open::{Open, OpenError};
use crate::registry::ApplicationName;
use crate::resources::{ResourceKind, ResourceName};
use crate::structure::Unsupported;
use authz::AccessLevel;

/// The members of a report that a reader of it does not name: the command's
/// own, passed through as they are.
pub(super) type Rest = BTreeMap<String, Open>;

/// An item of a report (a problem, a warning or a note): a `reason` and a
/// `message`, the `check` that found it when a check did, and the members its
/// reason carries beside them (the contract names them reason by reason:
/// `resource`, `file`, `line`..), written as they were put in with
/// [`Notice::with`]. Read back, what it does not name is kept as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Notice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(flatten)]
    pub more: Rest,
    /// Lines that a report in words writes under the message (escaped where
    /// they hold the project's text), never in its JSON.
    #[serde(skip)]
    pub said: Option<String>,
}

words! {
    /// The reason of a note of a check (`notes`): what it tells, which is
    /// not a problem and not a warning.
    NoteReason {
        /// A pulled Resource that the Manifest does not declare.
        PulledNotDeclared => "pulled-not-declared",
        /// A deploy updated a pulled structure that changed.
        StructureUpdated => "structure-updated",
        /// The project is type-checked against a browser's types.
        BrowserTypes => "browser-types",
        /// The installed SDK differs from the one this tool carries.
        SdkVersion => "sdk-version",
    }
}

words! {
    /// Of the note `browser-types`: whether the project's SDK has the
    /// declarations of the globals (`globals.d.ts`) its two lines name.
    Declarations {
        /// It has them.
        InSdk => "in-sdk",
        /// It is from before them.
        NotInSdk => "not-in-sdk",
    }
}

impl Notice {
    /// A note, with its `reason` and `message`.
    pub(super) fn note(reason: NoteReason, message: impl Into<String>) -> Self {
        Self::new(reason.word(), message)
    }

    /// An item with its `reason` and `message`.
    pub(super) fn new(reason: &str, message: impl Into<String>) -> Self {
        Self {
            check: None,
            reason: reason.to_owned(),
            message: message.into(),
            more: Rest::new(),
            said: None,
        }
    }

    /// The members of `members`, a type that writes a JSON object, beside
    /// those already there.
    pub(super) fn with_all(mut self, members: &impl Serialize) -> Self {
        if let Ok(Ok(read)) = Open::from_typed(members).map(|open| open.to::<Rest>()) {
            self.more.extend(read);
        }
        self
    }

    /// That `check` found it.
    pub(super) fn found_by(mut self, check: &str) -> Self {
        self.check = Some(check.to_owned());
        self
    }

    /// The member `name` read as `T`, when it is there and is one.
    pub(super) fn member<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.more.get(name).and_then(|member| member.to::<T>().ok())
    }

    /// Whether the member `name` holds `value`.
    pub(super) fn says(&self, name: &str, value: &(impl Serialize + ?Sized)) -> bool {
        Open::from_typed(value)
            .ok()
            .is_some_and(|wanted| self.more.get(name) == Some(&wanted))
    }

    /// The member `name`, with `value` (`null` for a `None`).
    pub(super) fn with(mut self, name: &str, value: &(impl Serialize + ?Sized)) -> Self {
        // A value that cannot be written as JSON (only a map with keys that
        // are not text) is shown as the words that say so, never as `null`.
        let written =
            Open::from_typed(value).unwrap_or_else(|_| Open::from("could not be written as JSON"));
        self.more.insert(name.to_owned(), written);
        self
    }
}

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

/// What `vibe versions --json` prints.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct VersionsOutput<'a> {
    pub application: &'a str,
    pub address: &'a str,
    pub serving_version: Option<u64>,
    pub latest_version: Option<u64>,
    pub versions: Vec<VersionOutput<'a>>,
}

/// One Version of [`VersionsOutput`].
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct VersionOutput<'a> {
    pub number: u64,
    pub git_commit: &'a str,
    pub deployed_at: Timestamp,
    pub deployed_by: &'a str,
    pub serving: bool,
}

/// What `vibe go-back --json` prints: the go-back the API answered, the
/// Application's address, and, when a Platform administrator has disabled
/// the Application, that and its warning.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct GoBackOutput<'a> {
    pub application: &'a ApplicationName,
    pub address: &'a str,
    pub serving_version: u64,
    pub was: u64,
    pub migrations_not_undone: &'a [Cow<'a, str>],
    pub disabled: Option<&'a DisabledView<'a>>,
    /// The `application-disabled` warning, only when it is disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<[Notice; 1]>,
}

/// What `vibe share`, `vibe unshare` and `vibe contributors add|remove` print
/// with `--json`: the entries this request added and removed, and who can
/// see the Application now.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct ChangedOutput<'a> {
    pub application: &'a str,
    pub address: &'a str,
    pub added: &'a [EntryView<'a>],
    pub removed: &'a [EntryView<'a>],
    pub visible_to: VisibleTo<'a>,
}

/// Who can see an Application: its Contributors, and whom it is shared
/// with, which is null to someone who is not a Contributor.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct VisibleTo<'a> {
    pub contributors: &'a [EntryView<'a>],
    pub shared_with: Option<&'a [EntryView<'a>]>,
}

/// What `vibe admin disable` and `vibe admin enable` print with `--json`: a
/// projection of the API's answer.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct SwitchOutput<'a> {
    pub application: &'a ApplicationName,
    pub address: &'a str,
    pub disabled: Option<&'a DisabledView<'a>>,
    pub changed: bool,
    /// Only for an enable: the Version that serves again, null for none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serving_version: Option<Option<u64>>,
}

/// What `vibe resources --json` prints: each Resource's public face and the
/// Builder's Access level, nothing of who registered it and when.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct ResourcesOutput<'a> {
    pub resources: Vec<ListedResourceOutput<'a>>,
}

/// One Resource of [`ResourcesOutput`].
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct ListedResourceOutput<'a> {
    pub name: &'a str,
    pub kind: ResourceKind,
    pub description: &'a str,
    pub owner: &'a str,
    pub contact: &'a str,
    pub your_access: Option<AccessLevel>,
}

/// What `vibe pull --json` prints.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct PullOutput<'a> {
    pub resource: &'a ResourceName,
    /// A database's; null for a Storage Resource.
    pub fingerprint: Option<&'a str>,
    pub your_access: AccessLevel,
    pub files: Vec<PulledFile<'a>>,
    pub unsupported: &'a [Unsupported],
    /// What was done with the test Users file; null for a deploy's pull.
    pub test_users: Option<&'a TestUsersDone>,
    /// A database's: relations no login reaches. Absent for Storage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<u64>,
}

/// One file of a pull and whether it was written.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct PulledFile<'a> {
    pub path: &'a str,
    pub changed: bool,
}

/// What a pull did with the test Users file.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct TestUsersDone {
    pub file: &'static str,
    pub changed: bool,
    pub grant: TestUsersGrant,
}

/// The Builder's own Grant, as copied into the test Users file.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct TestUsersGrant {
    /// `test_users::BUILDER`, a constant of the program's.
    pub group: &'static str,
    pub resource: ResourceName,
    pub access: AccessLevel,
}

#[cfg(test)]
mod tests {
    use crate::calendar::Timestamp;
    use serde_json::json;

    use super::Done;
    use super::{
        BuildFailed, DataLoss, DataLossMigrations, Destroys, MigrationLoss, Notice, Report, Rest,
        UncommittedChanges, error_done,
    };
    use super::{
        ChangedOutput, GoBackOutput, SwitchOutput, VersionOutput, VersionsOutput, VisibleTo,
    };
    use crate::answer::ErrorWords;
    use crate::api::wire::{DisabledView, EntryView};
    use crate::open::Open;
    use crate::registry::ApplicationName;
    use crate::resources::ResourceName;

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

    /// What `output` prints with `--json`, as the text on standard output.
    fn printed(output: &impl serde::Serialize) -> String {
        Done::of(output, String::new())
            .expect("written")
            .json
            .compact()
    }

    fn entry_view() -> EntryView<'static> {
        serde_json::from_value(json!({"user": "u1", "name": null,
            "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}))
        .expect("read")
    }

    #[test]
    fn vibe_versions_prints_these_members() {
        let output = VersionsOutput {
            application: "shop",
            address: "shop.example.test",
            serving_version: Some(2),
            latest_version: None,
            versions: vec![VersionOutput {
                number: 2,
                git_commit: "abc",
                deployed_at: Timestamp::test("2026-01-01T00:00:00Z"),
                deployed_by: "u0",
                serving: true,
            }],
        };
        assert_eq!(
            printed(&output),
            r#"{"address":"shop.example.test","application":"shop","latest_version":null,"serving_version":2,"versions":[{"deployed_at":"2026-01-01T00:00:00.000000Z","deployed_by":"u0","git_commit":"abc","number":2,"serving":true}]}"#
        );
    }

    #[test]
    fn vibe_go_back_prints_the_warning_only_when_the_application_is_disabled() {
        let undone = [std::borrow::Cow::Borrowed("0002_b")];
        let shop = ApplicationName::from("shop");
        let plain = GoBackOutput {
            application: &shop,
            address: "shop.example.test",
            serving_version: 1,
            was: 2,
            migrations_not_undone: &undone,
            disabled: None,
            warnings: None,
        };
        assert_eq!(
            printed(&plain),
            r#"{"address":"shop.example.test","application":"shop","disabled":null,"migrations_not_undone":["0002_b"],"serving_version":1,"was":2}"#
        );
        let disabled = DisabledView {
            since: Timestamp::test("2026-01-01T00:00:00Z"),
            by: "admin".into(),
        };
        let with = GoBackOutput {
            disabled: Some(&disabled),
            warnings: Some([Notice::new("application-disabled", "m")]),
            ..plain
        };
        assert_eq!(
            printed(&with),
            r#"{"address":"shop.example.test","application":"shop","disabled":{"by":"admin","since":"2026-01-01T00:00:00.000000Z"},"migrations_not_undone":["0002_b"],"serving_version":1,"warnings":[{"message":"m","reason":"application-disabled"}],"was":2}"#
        );
    }

    #[test]
    fn a_change_prints_the_entries_and_who_can_see_the_application() {
        let entries = [entry_view()];
        let output = ChangedOutput {
            application: "shop",
            address: "shop.example.test",
            added: &entries,
            removed: &[],
            visible_to: VisibleTo {
                contributors: &entries,
                shared_with: None,
            },
        };
        assert_eq!(
            printed(&output),
            r#"{"added":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u0","name":null,"user":"u1"}],"address":"shop.example.test","application":"shop","removed":[],"visible_to":{"contributors":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u0","name":null,"user":"u1"}],"shared_with":null}}"#
        );
    }

    #[test]
    fn disable_prints_no_serving_version_and_enable_prints_it_null_or_a_number() {
        let shop = ApplicationName::from("shop");
        let output = |serving_version| SwitchOutput {
            application: &shop,
            address: "shop.example.test",
            disabled: None,
            changed: true,
            serving_version,
        };
        assert_eq!(
            printed(&output(None)),
            r#"{"address":"shop.example.test","application":"shop","changed":true,"disabled":null}"#
        );
        assert_eq!(
            printed(&output(Some(None))),
            r#"{"address":"shop.example.test","application":"shop","changed":true,"disabled":null,"serving_version":null}"#
        );
        assert_eq!(
            printed(&output(Some(Some(3)))),
            r#"{"address":"shop.example.test","application":"shop","changed":true,"disabled":null,"serving_version":3}"#
        );
    }

    #[test]
    fn the_resources_output_has_six_members_each_sorted() {
        use super::{ListedResourceOutput, ResourcesOutput};
        use crate::resources::ResourceKind;
        let done = Done::of(
            &ResourcesOutput {
                resources: vec![ListedResourceOutput {
                    name: "orders",
                    kind: ResourceKind::Postgres,
                    description: "d",
                    owner: "o",
                    contact: "c",
                    your_access: None,
                }],
            },
            String::new(),
        )
        .expect("written");
        assert_eq!(
            done.json.compact(),
            r#"{"resources":[{"contact":"c","description":"d","kind":"postgres","name":"orders","owner":"o","your_access":null}]}"#
        );
    }

    #[test]
    fn the_pull_output_has_its_members_and_hidden_only_for_a_database() {
        use super::{PullOutput, PulledFile, TestUsersDone, TestUsersGrant};
        use authz::AccessLevel;
        let users = TestUsersDone {
            file: "test-users.json",
            changed: true,
            grant: TestUsersGrant {
                group: "builders",
                resource: "orders".into(),
                access: AccessLevel::Read,
            },
        };
        let orders = ResourceName::from("orders");
        let files = ResourceName::from("files");
        let database = Done::of(
            &PullOutput {
                resource: &orders,
                fingerprint: Some("ff"),
                your_access: AccessLevel::Read,
                files: vec![PulledFile {
                    path: "a.ts",
                    changed: false,
                }],
                unsupported: &[],
                test_users: Some(&users),
                hidden: Some(2),
            },
            String::new(),
        )
        .expect("written");
        assert_eq!(
            database.json.compact(),
            r#"{"files":[{"changed":false,"path":"a.ts"}],"fingerprint":"ff","hidden":2,"resource":"orders","test_users":{"changed":true,"file":"test-users.json","grant":{"access":"read","group":"builders","resource":"orders"}},"unsupported":[],"your_access":"read"}"#
        );
        let storage = Done::of(
            &PullOutput {
                resource: &files,
                fingerprint: None,
                your_access: AccessLevel::Write,
                files: Vec::new(),
                unsupported: &[],
                test_users: None,
                hidden: None,
            },
            String::new(),
        )
        .expect("written");
        assert_eq!(
            storage.json.compact(),
            r#"{"files":[],"fingerprint":null,"resource":"files","test_users":null,"unsupported":[],"your_access":"write"}"#
        );
    }
}
