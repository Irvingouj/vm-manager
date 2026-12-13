//! A sample of every answer the host gives that the SDK reads, made by the
//! host's own writers, and the file `sdk/wire-samples.json` that holds them
//! (docs/adr/0031). `sdk/check.js` reads each sample with `sdk/wire.js`, so a
//! shape the host writes and `wire.ts` does not read, or the other way, fails
//! a test on one side or the other.
//!
//! Made here by the host's own types ([`super::wire`]) and writers: a
//! result (`Rows::into_wire`), each refusal (the constructors of [`Refusal`],
//! those of a `fetch`), each failure (the constructors of [`Failed`], one
//! for each kind and each limit), a file's metadata, a `storage.get`'s file
//! and a `storage.list`'s page (`StorageWork::answer`), a `tx.begin`'s
//! answer, a `fetch`'s and a `whoami`'s, and a history (`own_db`'s writer,
//! through its test-only `samples`). A shape of the gateway that is not
//! here is a shape the SDK does not read: `sdk/check.js` reads every sample
//! with `sdk/src/wire.ts`, and every kind of failure and refusal has one.
//!
//! To rewrite the file: `VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples`.

#[cfg(test)]
mod tests {
    use authz::{AccessLevel, Reason as Why};
    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    use super::super::storage::Done;
    use super::super::vocabulary::{FailureKind, LimitWord, Reason};
    use super::super::wire::{Why as Unreached, every_answer};
    use super::super::{Failed, Kinds, Refusal, Said, fetch};
    use crate::check;
    use crate::executor::{Affected, Rows, Values};
    use crate::outbound::ListOf;
    use crate::resources::ResourceKind;
    use crate::storage::key::Rule;
    use crate::storage::{Metadata, Page, Unreachable};

    fn refusals() -> Vec<Refusal> {
        let kinds = |asked, declared, registered| Kinds {
            asked,
            declared,
            registered,
        };
        let plain = kinds(ResourceKind::Postgres, None, None);
        let user = crate::user::UserId::from("u-1");
        let of =
            |reason, kinds| Refusal::of(reason, AccessLevel::Write, "devops", &user, None, kinds);
        let mut all = vec![
            Refusal::no_request(),
            Refusal::unknown_operation("nope"),
            Refusal::application_disabled(),
            Refusal::grants_unknown("devops"),
            Refusal::log_unavailable(Some("devops")),
            Refusal::log_unavailable(None),
            of(Why::NotOwnDatabase, plain),
            of(Why::NotDeclared, plain),
            of(Why::NotRegistered, plain),
            of(
                Why::NotDeclared,
                kinds(ResourceKind::Storage, Some(ResourceKind::Postgres), None),
            ),
            of(
                Why::NotRegistered,
                kinds(ResourceKind::Postgres, None, Some(ResourceKind::Storage)),
            ),
            of(
                Why::DeclaredLower {
                    declared: AccessLevel::Read,
                    needed: AccessLevel::Write,
                },
                plain,
            ),
            of(
                Why::NoGrant {
                    held: None,
                    through: None,
                    needed: AccessLevel::Read,
                },
                plain,
            ),
            of(
                Why::NoGrant {
                    held: Some(AccessLevel::Structure),
                    through: Some(authz::Holder::Group("analysts")),
                    needed: AccessLevel::Read,
                },
                plain,
            ),
            of(
                Why::NoGrant {
                    held: Some(AccessLevel::Structure),
                    through: Some(authz::Holder::PlatformGroup("on-call")),
                    needed: AccessLevel::Read,
                },
                plain,
            ),
            fetch::not_https(Some("example.com")),
            fetch::not_https(None),
            fetch::platform_itself("api.example.test"),
            fetch::not_listed("example.com", ListOf::Installation),
            fetch::address_not_allowed("internal.example.com"),
            fetch::secret_unavailable("example.com"),
            fetch::redirected(
                fetch::not_listed("b.example.com", ListOf::Installation),
                Some("a.example.com"),
            ),
            fetch::redirected(
                fetch::not_https(Some("b.example.com")),
                Some("a.example.com"),
            ),
            fetch::redirected(
                fetch::address_not_allowed("internal.example.com"),
                Some("a.example.com"),
            ),
            fetch::redirected(
                fetch::platform_itself("api.example.test"),
                Some("a.example.com"),
            ),
            fetch::with_host(Refusal::no_request(), Some("example.com")),
            fetch::with_host(Refusal::application_disabled(), Some("example.com")),
            fetch::with_host(Refusal::log_unavailable(None), Some("example.com")),
        ];
        all.sort_by_key(|refusal| refusal.reason);
        all
    }

    /// One failure of every kind, and of every limit and every reason a
    /// `fetch` could not reach a host.
    fn failures() -> Vec<Failed> {
        let refused = check::check("select 1; select 2").err();
        let mut all: Vec<Failed> = refused.iter().map(Failed::statement).collect();
        all.extend([
            Failed::database("23505", "duplicate key"),
            Failed::unavailable(),
            Failed::body_failed(),
            Failed::malformed("`sql` must be one statement, as a string"),
            Failed::no_transaction(),
            Failed::read_only_resource("use query"),
            Failed::key_conflict(),
            Failed::full(),
            Failed::transaction_aborted(),
            Failed::redirect(),
            Failed::body_not_replayable(),
            Failed::range_not_satisfiable(1234),
        ]);
        all.extend(
            [
                Rule::Empty,
                Rule::TooLong,
                Rule::TooDeep,
                Rule::EmptySegment,
                Rule::SegmentTooLong,
                Rule::DotSegment,
                Rule::Character,
                Rule::NotNfc,
                Rule::Reserved,
            ]
            .into_iter()
            .map(Failed::invalid_key),
        );
        all.extend(
            [
                Unreachable::Link,
                Unreachable::NotAFile,
                Unreachable::OtherFilesystem,
            ]
            .into_iter()
            .map(Failed::not_reachable),
        );
        all.extend(LimitWord::ALL.iter().map(|limit| Failed::limit(*limit)));
        all.extend(Unreached::ALL.iter().copied().map(Failed::unreachable));
        all
    }

    /// What the host's own check says of each name of a corpus: the length
    /// bounds, the characters, the hyphens, `xn--`, and each reserved name.
    /// `sdk/check.js` holds the SDK's `checkName` to every verdict, so that the
    /// two checks (`registry::ApplicationName::new`, `tooling/manifest.ts`) cannot drift.
    fn names() -> Vec<Value> {
        use crate::registry::{ApplicationName, NameProblem};
        let long = |n: usize| "a".repeat(n);
        let mut corpus: Vec<String> = [
            "incident-board",
            "a",
            "a1",
            "0a",
            "9",
            "a-b",
            "a--b",
            "",
            "-",
            "-a",
            "a-",
            "A",
            "Ab",
            "a_b",
            "a b",
            "a.b",
            "a/b",
            "a\n",
            "\na",
            "xn--abc",
            "xn--",
            "xn-a",
            "xn-",
            "axn--",
            "ä",
            "名",
            "a\u{0}b",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        corpus.extend([long(62), long(63), long(64), long(100)]);
        corpus.extend(
            crate::origin::RESERVED_NAMES
                .iter()
                .map(|name| (*name).to_owned()),
        );
        corpus.extend(
            crate::origin::RESERVED_NAMES
                .iter()
                .flat_map(|name| [format!("{name}s"), format!("-{name}"), name.to_uppercase()]),
        );
        corpus
            .into_iter()
            .map(|name| {
                let verdict = match ApplicationName::new(&name) {
                    Ok(_) => "valid",
                    Err(NameProblem::Invalid) => "invalid",
                    Err(NameProblem::Reserved) => "reserved",
                };
                json!({ "name": name, "verdict": verdict })
            })
            .collect()
    }

    /// Every call the SDK makes, as the host's own readers take it: each is
    /// read by the reader of its operation (`args.rs`, which refuses a member
    /// it does not know), and `sdk/check.js` holds what the SDK sends to the
    /// same member names, operation by operation.
    fn requests() -> Vec<Value> {
        use super::super::args::{Args, Begin, Call, Shape, read_end, read_history, read_storage};
        use crate::storage::cursor::Sealer;
        use crate::storage::{Delimiter, Kind, Position};
        let sealer = Sealer::new(&[0; 32]);
        let cursor = sealer.seal(
            "marketing",
            "reports/",
            Delimiter::Slash,
            &Position {
                last: "reports/q3.pdf".into(),
                kind: Kind::File,
            },
        );
        let sql = |target: Value| {
            let mut args = target;
            args["sql"] = json!("select $1");
            args["params"] = json!(["1"]);
            args["values"] = json!("text");
            ("sql", args)
        };
        let history = |more: Value| {
            let mut args = json!({
                "own": true, "as": "user", "schema": "public", "table": "tasks", "limit": 100, "values": "text",
            });
            for (name, value) in more.as_object().into_iter().flatten() {
                args[name] = value.clone();
            }
            ("history", args)
        };
        let begin = |more: Value| {
            let mut args = json!({ "resource": "devops", "as": "user", "access": "write" });
            for (name, value) in more.as_object().into_iter().flatten() {
                args[name] = value.clone();
            }
            ("tx.begin", args)
        };
        let file = |operation: &'static str, more: Value| {
            let mut args = json!({ "resource": "marketing", "as": "user" });
            for (name, value) in more.as_object().into_iter().flatten() {
                args[name] = value.clone();
            }
            (operation, args)
        };
        let calls: Vec<(&'static str, Value)> = vec![
            sql(json!({ "resource": "devops", "as": "user" })),
            sql(json!({ "own": true, "as": "application" })),
            sql(json!({ "tx": "tx-1" })),
            begin(json!({})),
            begin(json!({ "isolation": "serializable" })),
            (
                "tx.begin",
                json!({ "own": true, "as": "application", "access": "read" }),
            ),
            ("tx.commit", json!({ "tx": "tx-1" })),
            ("tx.rollback", json!({ "tx": "tx-1" })),
            history(json!({})),
            history(json!({ "key": { "id": "1" } })),
            history(json!({ "before": "5" })),
            history(json!({ "key": { "id": "1" }, "before": "5" })),
            (
                "enqueue",
                json!({ "name": "digest", "payload_json": r#"{"team":"ops"}"# }),
            ),
            file("storage.head", json!({ "key": "reports/q3.pdf" })),
            file("storage.get", json!({ "key": "reports/q3.pdf" })),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf", "range": { "offset": 100, "length": 50 } }),
            ),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf", "range": { "suffix": 500 } }),
            ),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf", "range": { "header": "bytes=100-149" } }),
            ),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf", "only_if": {
                    "etag_matches": "0123456789abcdef0123456789abcdef",
                    "etag_does_not_match": "fedcba9876543210fedcba9876543210",
                    "uploaded_before": "2026-12-04T10:15:30Z",
                    "uploaded_after": "2026-12-01T00:00:00Z" } }),
            ),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf", "only_if": { "headers": {
                    "if_match": "\"a\"", "if_none_match": "\"b\"",
                    "if_modified_since": "Sun, 06 Nov 1994 08:49:37 GMT",
                    "if_unmodified_since": "Sun, 06 Nov 1994 08:49:37 GMT",
                    "if_range": "\"a\"" } } }),
            ),
            file(
                "storage.get",
                json!({ "key": "reports/q3.pdf",
                    "range": { "header": "bytes=0-99" },
                    "only_if": { "headers": { "if_range": "\"a\"" } } }),
            ),
            file("storage.delete", json!({ "key": "reports/q3.pdf" })),
            file(
                "storage.put",
                json!({ "key": "reports/q3.pdf", "body": "text" }),
            ),
            file(
                "storage.put",
                json!({ "key": "reports/q3.pdf", "body": "text", "content_type": "text/plain" }),
            ),
            file("storage.list", json!({})),
            file(
                "storage.list",
                json!({ "prefix": "reports/", "delimiter": "/", "limit": 10, "cursor": cursor }),
            ),
        ];
        calls
            .into_iter()
            .map(|(operation, args)| {
                let read = Args::of(args.clone());
                let taken = match operation {
                    "sql" => Call::read(&read).is_ok(),
                    "tx.begin" => Begin::read(&read).is_ok(),
                    "tx.commit" | "tx.rollback" => read_end(&read).is_ok(),
                    "history" => read_history(&read).is_ok(),
                    "enqueue" => read.enqueue().is_some(),
                    "storage.put" => read_storage(Shape::Put, read, &sealer).is_ok(),
                    "storage.list" => read_storage(Shape::List, read, &sealer).is_ok(),
                    "storage.get" => read_storage(Shape::Get, read, &sealer).is_ok(),
                    _ => read_storage(Shape::Key, read, &sealer).is_ok(),
                };
                assert!(taken, "the host does not take {operation} {args}");
                json!({ "operation": operation, "args": args })
            })
            .collect()
    }

    fn wire_of(said: Said) -> Value {
        said.into_boundary().answer.into_value()
    }

    /// The text of `sdk/wire-samples.json`.
    #[must_use]
    pub fn render() -> String {
        let rows =
            |types: Vec<u32>, columns: Vec<&str>, rows: Vec<Value>, affected: Option<u64>| {
                wire_of(Said::rows(
                    Rows {
                        columns: columns.into_iter().map(str::to_owned).collect(),
                        types,
                        rows: rows.into_iter().map(crate::open::Open::from).collect(),
                        affected,
                    }
                    .into_wire(
                        if affected.is_some() {
                            Affected::Included
                        } else {
                            Affected::Omitted
                        },
                        Values::Text,
                    ),
                ))
            };
        let metadata = || Metadata {
            key: "reports/q3.pdf".into(),
            size: 1234,
            content_type: "application/pdf".into(),
            modified: crate::calendar::Timestamp::from_unix_seconds(1_700_000_000),
            etag: "0123456789abcdef0123456789abcdef".into(),
        };
        let page = |files: Vec<Metadata>, folders: Vec<String>, cursor: Option<&str>| {
            wire_of(
                super::super::storage::StorageWork::answer(Done::List(
                    Page {
                        files,
                        folders,
                        next: None,
                    },
                    cursor.map(str::to_owned),
                ))
                .said,
            )
        };
        // Every answer type of `wire.rs` makes its own samples (the sealed
        // trait requires them); the file keeps each under its key, the
        // metadata ones as the bare `ok` the SDK reads.
        let mut answered: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (key, saids) in every_answer() {
            let bare = matches!(key, "infos" | "files" | "unserved");
            answered.insert(
                key,
                saids
                    .into_iter()
                    .map(|said| {
                        let value = wire_of(said);
                        if bare { value["ok"].clone() } else { value }
                    })
                    .collect(),
            );
        }
        let mut of = |key: &str| answered.remove(key).unwrap_or_default();
        let sample = json!({
            "//": "Made by crates/vibe/src/gateway/wire_samples.rs. Do not edit: VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples",
            "tables": [
                rows(vec![23, 25, 16], vec!["id", "name", "ok"], vec![json!(["1", "a", "t"]), json!(["2", null, "f"])], None),
                rows(vec![], vec![], vec![], Some(3)),
            ],
            "refusals": refusals().iter().map(|r| wire_of(Said::refusal(r))["refused"].clone()).collect::<Vec<_>>(),
            "failures": failures().iter().map(|f| wire_of(Said::failure(f))["error"].clone()).collect::<Vec<_>>(),
            "infos": of("infos"),
            "heads": of("heads"),
            "files": of("files"),
            "unserved": of("unserved"),
            "lists": [
                page(vec![metadata()], vec!["reports/old/".into()], Some("sealed-cursor")),
                page(vec![], vec![], None),
            ],
            "deletes": of("deletes"),
            "begins": of("begins"),
            "histories": crate::own_db::history_samples().into_iter().map(|answer| wire_of(Said::changes(answer))).collect::<Vec<_>>(),
            "whoami": of("whoami"),
            "fetches": of("fetches"),
            "names": names(),
            "requests": requests(),
        });
        let mut text = serde_json::to_string_pretty(&sample).unwrap_or_default();
        text.push('\n');
        text
    }

    fn path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/wire-samples.json")
    }

    #[test]
    fn every_kind_of_failure_and_every_reason_of_refusal_has_a_sample() {
        let kinds: Vec<FailureKind> = failures().iter().map(Failed::kind).collect();
        for kind in FailureKind::ALL {
            assert!(kinds.contains(kind), "no failure sample of {}", kind.word());
        }
        let reasons: Vec<Reason> = refusals().iter().map(Refusal::kind).collect();
        for reason in Reason::ALL {
            assert!(
                reasons.contains(reason),
                "no refusal sample of {}",
                reason.word()
            );
        }
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test's switch for the developer who writes the SDK's file again, not a setting of the program"
    )]
    fn the_sdks_samples_are_what_the_hosts_writers_make() {
        let rendered = render();
        if std::env::var_os("VIBE_WRITE_VOCABULARY").is_some() {
            std::fs::write(path(), &rendered).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(path()).unwrap_or_default();
        assert!(
            committed == rendered,
            "sdk/wire-samples.json is not what gateway/wire_samples.rs makes: run `VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples`"
        );
    }
}
