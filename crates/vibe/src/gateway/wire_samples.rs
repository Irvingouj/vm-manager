//! A sample of every answer the host gives that the SDK reads, made by the
//! host's own writers, and the file `sdk/wire-samples.json` that holds them
//! (docs/adr/0031). `sdk/check.js` reads each sample with `sdk/wire.js`, so a
//! shape the host writes and `wire.ts` does not read, or the other way, fails
//! a test on one side or the other.
//!
//! Made here by the host's code: a result (`Rows::into_wire`), each refusal
//! (the constructors of [`Refusal`], those of a `fetch`), a statement the
//! check refused, a file's metadata. Written here as the host's `answer_of`
//! and `storage.rs` write them, because those are built in place and not by a
//! function a test can call: the failures `database`, `limit`, `unavailable`
//! and `body-failed`. Not here: the answers of `history` and `storage.list`
//! (their writers are private to their modules; see the ADR's list).
//!
//! To rewrite the file: `VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples`.

#[cfg(test)]
mod tests {
    use authz::{AccessLevel, Reason as Why};
    use serde_json::{Value, json};

    use super::super::{
        Kinds, Refusal, error_to_wire, fetch, ok_to_wire, refused_to_wire, storage,
    };
    use crate::check;
    use crate::executor::{Rows, Values};
    use crate::resources::ResourceKind;
    use crate::storage::Metadata;

    fn refusals() -> Vec<Value> {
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
        all.iter().map(Refusal::to_wire).collect()
    }

    fn failures() -> Vec<Value> {
        let refused = check::check("select 1; select 2").err();
        vec![
            refused.as_ref().map(refused_to_wire).unwrap_or(Value::Null),
            error_to_wire(
                json!({ "kind": "database", "code": "23505", "message": "duplicate key" }),
            ),
            error_to_wire(json!({ "kind": "limit", "limit": "rows" })),
            error_to_wire(json!({ "kind": "unavailable" })),
            error_to_wire(json!({ "kind": "body-failed" })),
        ]
    }

    /// The text of `sdk/wire-samples.json`.
    #[must_use]
    pub fn render() -> String {
        let rows =
            |types: Vec<u32>, columns: Vec<&str>, rows: Vec<Value>, affected: Option<u64>| {
                ok_to_wire(
                    Rows {
                        columns: columns.into_iter().map(str::to_owned).collect(),
                        types,
                        rows,
                        affected,
                    }
                    .into_wire(affected.is_some(), Values::Text),
                )
            };
        let metadata = Metadata {
            key: "reports/q3.pdf".into(),
            size: 1234,
            content_type: "application/pdf".into(),
            modified: 1_700_000_000,
        };
        let sample = json!({
            "//": "Made by crates/vibe/src/gateway/wire_samples.rs. Do not edit: VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib wire_samples",
            "tables": [
                rows(vec![23, 25, 16], vec!["id", "name", "ok"], vec![json!(["1", "a", "t"]), json!(["2", null, "f"])], None),
                rows(vec![], vec![], vec![], Some(3)),
            ],
            "refusals": refusals().into_iter().map(|wire| wire["refused"].clone()).collect::<Vec<_>>(),
            "failures": failures().into_iter().map(|wire| wire["error"].clone()).collect::<Vec<_>>(),
            "infos": [Value::Object(storage::metadata_json(&metadata))],
        });
        let mut text = serde_json::to_string_pretty(&sample).unwrap_or_default();
        text.push('\n');
        text
    }

    fn path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/wire-samples.json")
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
