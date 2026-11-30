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
    use serde_json::{Value, json};

    use super::super::storage::{Done, info_of};
    use super::super::vocabulary::{FailureKind, LimitWord, Reason};
    use super::super::wire::{Begun, Fetched, Stream, Who, Whoami, Why as Unreached};
    use super::super::{Failed, Kinds, Refusal, Said, fetch};
    use crate::check;
    use crate::executor::{Rows, Values};
    use crate::resources::ResourceKind;
    use crate::storage::{Metadata, Page};

    fn refusals() -> Vec<Refusal> {
        let kinds = |asked, declared, registered| Kinds {
            asked,
            declared,
            registered,
        };
        let plain = kinds(ResourceKind::Postgres, None, None);
        let of =
            |reason, kinds| Refusal::of(reason, AccessLevel::Write, "devops", "u-1", None, kinds);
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
                    needed: AccessLevel::Read,
                },
                plain,
            ),
            of(
                Why::NoGrant {
                    held: Some(AccessLevel::Structure),
                    needed: AccessLevel::Read,
                },
                plain,
            ),
            fetch::not_https(Some("example.com")),
            fetch::not_https(None),
            fetch::platform_itself("api.example.test"),
            fetch::not_listed("example.com", false),
            fetch::address_not_allowed("internal.example.com"),
            fetch::redirected(
                fetch::not_listed("b.example.com", false),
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
            Failed::invalid_key("empty", "a key is not empty"),
            Failed::key_conflict(),
            Failed::full(),
            Failed::not_reachable("link"),
            Failed::transaction_aborted(),
            Failed::redirect(),
            Failed::body_not_replayable(),
        ]);
        all.extend(LimitWord::ALL.iter().map(|limit| Failed::limit(*limit)));
        all.extend(
            [
                Unreached::Dns,
                Unreached::Connect,
                Unreached::Tls,
                Unreached::Protocol,
            ]
            .into_iter()
            .map(Failed::unreachable),
        );
        all
    }

    fn wire_of(said: Said) -> Value {
        said.into_boundary()
    }

    /// The text of `sdk/wire-samples.json`.
    #[must_use]
    pub fn render() -> String {
        let rows =
            |types: Vec<u32>, columns: Vec<&str>, rows: Vec<Value>, affected: Option<u64>| {
                wire_of(Said::ok_built(
                    Rows {
                        columns: columns.into_iter().map(str::to_owned).collect(),
                        types,
                        rows,
                        affected,
                    }
                    .into_wire(affected.is_some(), Values::Text),
                ))
            };
        let metadata = || Metadata {
            key: "reports/q3.pdf".into(),
            size: 1234,
            content_type: "application/pdf".into(),
            modified: 1_700_000_000,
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
                .1,
            )
        };
        let groups = vec!["builders".to_owned()];
        let sample = json!({
            "//": "Made by crates/vibe/src/gateway/wire_samples.rs. Do not edit: VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples",
            "tables": [
                rows(vec![23, 25, 16], vec!["id", "name", "ok"], vec![json!(["1", "a", "t"]), json!(["2", null, "f"])], None),
                rows(vec![], vec![], vec![], Some(3)),
            ],
            "refusals": refusals().iter().map(|r| wire_of(Said::refusal(r))["refused"].clone()).collect::<Vec<_>>(),
            "failures": failures().iter().map(|f| wire_of(Said::failure(f))["error"].clone()).collect::<Vec<_>>(),
            "infos": [wire_of(Said::ok(&info_of(&metadata())))["ok"].clone()],
            "heads": [wire_of(Said::ok(&Some(info_of(&metadata())))), wire_of(Said::ok_null())],
            "files": [wire_of(Said::ok(&super::super::wire::Opened { info: info_of(&metadata()), body: Stream { stream: 7 } }))["ok"].clone()],
            "lists": [
                page(vec![metadata()], vec!["reports/old/".into()], Some("sealed-cursor")),
                page(vec![], vec![], None),
            ],
            "deletes": [wire_of(Said::ok_empty())],
            "begins": [wire_of(Said::ok(&Begun { tx: "tx-1" }))],
            "histories": crate::own_db::history_samples().into_iter().map(|answer| wire_of(Said::ok_built(answer))).collect::<Vec<_>>(),
            "whoami": [wire_of(Said::ok(&Whoami { user: Who { id: "ada", groups: &groups }, application: "tickets", version: 3, request: "req-1" }))],
            "fetches": [wire_of(Said::ok(&Fetched {
                status: 200, status_text: "OK", headers: vec![("content-type", "text/plain".into())],
                url: "https://example.com/", redirected: false, body: Some(Stream { stream: 9 }),
            }))],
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
