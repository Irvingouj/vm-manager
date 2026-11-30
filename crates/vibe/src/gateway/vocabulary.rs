//! The words the host says to Application code, written once, and the file
//! `sdk/src/vocabulary.ts` rendered from them (docs/adr/0031).
//!
//! The SDK reads the host's words (a refusal's `reason`, a failure's `kind`,
//! a limit's name, the words of a change of structure, the Resource kinds,
//! the levels of Access, the actors of a Change) and the type numbers of
//! the values it reads as more than text. Each list is here, as an enum
//! whose `word` is exhaustive; `sdk/src/vocabulary.ts` is what [`render`]
//! writes, and the test below fails when it is not. To change a word: change
//! it here, run
//!
//! ```text
//! VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib vocabulary
//! ```
//!
//! and `node sdk/build.js`.
//!
//! The gateway writes these words through these enums only (`word()` and
//! the serde derive that renders the same literal): no writer of the
//! gateway holds one as a text. The words of files this work does not own
//! (the boundary's and the runner's) stay literals there, and a test of
//! this crate holds each reachable one equal to the enum's word
//! (`words_held_elsewhere`); the sites that wait are listed in
//! `docs/adr/0031-the-sdk-is-one-typescript-program.md`, "What waits".

words! {
    /// Why an operation was refused (blackbox/CONTRACT.md, "Refusal reasons").
    Reason {
        NoRequest => "no-request",
        UnknownOperation => "unknown-operation",
        NotOwnDatabase => "not-own-database",
        NotDeclared => "not-declared",
        NotRegistered => "not-registered",
        DeclaredLower => "declared-lower",
        NoGrant => "no-grant",
        GrantsUnknown => "grants-unknown",
        LogUnavailable => "log-unavailable",
        ApplicationDisabled => "application-disabled",
        NotHttps => "not-https",
        PlatformItself => "platform-itself",
        HostNotListed => "host-not-listed",
        AddressNotAllowed => "address-not-allowed",
    }
}

words! {
    /// What kind an operation's failure is (`{ error: { kind } }`).
    FailureKind {
        BodyFailed => "body-failed",
        BodyNotReplayable => "body-not-replayable",
        Database => "database",
        Full => "full",
        InvalidKey => "invalid-key",
        KeyConflict => "key-conflict",
        Limit => "limit",
        Malformed => "malformed",
        NoTransaction => "no-transaction",
        NotReachable => "not-reachable",
        ReadOnlyResource => "read-only-resource",
        Redirect => "redirect",
        Statement => "statement",
        TransactionAborted => "transaction-aborted",
        Unavailable => "unavailable",
        Unreachable => "unreachable",
    }
}

words! {
    /// The bound a `limit` failure names.
    LimitWord {
        Arguments => "arguments",
        Bytes => "bytes",
        Calls => "calls",
        Headers => "headers",
        Redirects => "redirects",
        Rows => "rows",
        Time => "time",
        Transactions => "transactions",
    }
}

words! {
    /// Who an operation is made as.
    OperationActor {
        User => "user",
        Application => "application",
    }
}

words! {
    /// A level of Access, as a refusal says it (`authz::AccessLevel`).
    AccessWord {
        Structure => "structure",
        Read => "read",
        Write => "write",
    }
}

impl From<authz::AccessLevel> for AccessWord {
    /// Exhaustive: a level added there does not compile until it has a word.
    fn from(level: authz::AccessLevel) -> Self {
        match level {
            authz::AccessLevel::Structure => Self::Structure,
            authz::AccessLevel::Read => Self::Read,
            authz::AccessLevel::Write => Self::Write,
        }
    }
}

words! {
    /// A kind of Resource, as a refusal says it (`resources::ResourceKind`).
    KindWord {
        Postgres => "postgres",
        Storage => "storage",
    }
}

impl From<crate::resources::ResourceKind> for KindWord {
    /// Exhaustive: a kind added there does not compile until it has a word.
    fn from(kind: crate::resources::ResourceKind) -> Self {
        match kind {
            crate::resources::ResourceKind::Postgres => Self::Postgres,
            crate::resources::ResourceKind::Storage => Self::Storage,
        }
    }
}

words! {
    /// The rule of "Keys" an `invalid-key` failure names (`storage::key::Rule`).
    KeyRule {
        Empty => "empty",
        TooLong => "too-long",
        TooDeep => "too-deep",
        EmptySegment => "empty-segment",
        SegmentTooLong => "segment-too-long",
        DotSegment => "dot-segment",
        Character => "character",
        NotNfc => "not-nfc",
        Reserved => "reserved",
    }
}

impl From<crate::storage::key::Rule> for KeyRule {
    /// Exhaustive: a rule added there does not compile until it has a word.
    fn from(rule: crate::storage::key::Rule) -> Self {
        use crate::storage::key::Rule;
        match rule {
            Rule::Empty => Self::Empty,
            Rule::TooLong => Self::TooLong,
            Rule::TooDeep => Self::TooDeep,
            Rule::EmptySegment => Self::EmptySegment,
            Rule::SegmentTooLong => Self::SegmentTooLong,
            Rule::DotSegment => Self::DotSegment,
            Rule::Character => Self::Character,
            Rule::NotNfc => Self::NotNfc,
            Rule::Reserved => Self::Reserved,
        }
    }
}

words! {
    /// Why something on the way to a Storage key cannot be reached
    /// (`storage::Unreachable`).
    UnreachableWord {
        Link => "link",
        NotAFile => "not-a-file",
        OtherFilesystem => "other-filesystem",
    }
}

impl From<crate::storage::Unreachable> for UnreachableWord {
    /// Exhaustive: a reason added there does not compile until it has a word.
    fn from(why: crate::storage::Unreachable) -> Self {
        use crate::storage::Unreachable;
        match why {
            Unreachable::Link => Self::Link,
            Unreachable::NotAFile => Self::NotAFile,
            Unreachable::OtherFilesystem => Self::OtherFilesystem,
        }
    }
}

words! {
    /// Why a `fetch` could not reach the host.
    ReachWord {
        Dns => "dns",
        Connect => "connect",
        Tls => "tls",
        Protocol => "protocol",
    }
}

/// Everything below renders `sdk/src/vocabulary.ts` and holds the lists:
/// tests only.
#[cfg(test)]
mod render {
    use tokio_postgres::types::Type;

    use super::{
        AccessWord, FailureKind, KeyRule, KindWord, LimitWord, OperationActor, Reason,
        UnreachableWord,
    };
    use crate::check::Reason as StatementReason;
    use crate::own_db::ChangeKind;

    // Written by the Change history's own database (`own_db`), not by the
    // gateway: only the SDK's lists are rendered from them.
    words! {
        /// Who made a change of the Change history.
        ChangeActor {
            User => "user",
            Application => "application",
            Migration => "migration",
        }
    }

    words! {
        /// What a change of structure that changed data was.
        StructureWord {
            ColumnType => "column-type",
            ColumnDropped => "column-dropped",
            TableDropped => "table-dropped",
            TableReplaced => "table-replaced",
            TableRewritten => "table-rewritten",
            EnumValueRenamed => "enum-value-renamed",
            PartitionAttached => "partition-attached",
            PartitionDetached => "partition-detached",
        }
    }

    /// The Resource kinds, by the host's own enum (`resources::ResourceKind`).
    #[must_use]
    pub fn resource_kinds() -> Vec<&'static str> {
        use crate::resources::ResourceKind;
        // Exhaustive: a kind added there does not compile until it is listed.
        let all = |kind: ResourceKind| match kind {
            ResourceKind::Postgres | ResourceKind::Storage => {
                [ResourceKind::Postgres, ResourceKind::Storage]
            }
        };
        all(ResourceKind::Postgres)
            .into_iter()
            .map(ResourceKind::name)
            .collect()
    }

    /// The levels of Access a Manifest declares and a Grant gives, by the
    /// host's own enum (`registry::Access`).
    #[must_use]
    pub fn access_levels() -> Vec<&'static str> {
        use crate::registry::Access;
        let all = |access: Access| match access {
            Access::Structure | Access::Read | Access::Write => {
                [Access::Structure, Access::Read, Access::Write]
            }
        };
        all(Access::Read).into_iter().map(Access::word).collect()
    }

    /// The types the SDK reads as more than text, by name and number (the
    /// numbers are `tokio_postgres`'s own, which are Postgres's).
    fn scalar_types() -> Vec<(&'static str, u32)> {
        vec![
            ("BOOL", Type::BOOL.oid()),
            ("INT2", Type::INT2.oid()),
            ("INT4", Type::INT4.oid()),
            ("OID", Type::OID.oid()),
            ("FLOAT4", Type::FLOAT4.oid()),
            ("FLOAT8", Type::FLOAT8.oid()),
        ]
    }

    /// Each array type the SDK reads as an array, and its element type: the
    /// scalars above, or `None` where the elements stay text.
    fn array_types() -> Vec<(u32, Option<u32>)> {
        let read = |array: &Type, element: &Type| (array.oid(), Some(element.oid()));
        let text = |array: &Type| (array.oid(), None);
        vec![
            read(&Type::BOOL_ARRAY, &Type::BOOL),
            read(&Type::INT2_ARRAY, &Type::INT2),
            read(&Type::INT4_ARRAY, &Type::INT4),
            read(&Type::OID_ARRAY, &Type::OID),
            read(&Type::FLOAT4_ARRAY, &Type::FLOAT4),
            read(&Type::FLOAT8_ARRAY, &Type::FLOAT8),
            text(&Type::BYTEA_ARRAY),
            text(&Type::CHAR_ARRAY),
            text(&Type::NAME_ARRAY),
            text(&Type::INT8_ARRAY),
            text(&Type::INT2_VECTOR_ARRAY),
            text(&Type::REGPROC_ARRAY),
            text(&Type::TEXT_ARRAY),
            text(&Type::OID_VECTOR_ARRAY),
            text(&Type::BPCHAR_ARRAY),
            text(&Type::VARCHAR_ARRAY),
            text(&Type::XML_ARRAY),
            text(&Type::JSON_ARRAY),
            text(&Type::JSONB_ARRAY),
            text(&Type::UUID_ARRAY),
            text(&Type::NUMERIC_ARRAY),
            text(&Type::DATE_ARRAY),
            text(&Type::TIME_ARRAY),
            text(&Type::TIMESTAMP_ARRAY),
            text(&Type::TIMESTAMPTZ_ARRAY),
            text(&Type::INTERVAL_ARRAY),
            text(&Type::TIMETZ_ARRAY),
            text(&Type::BIT_ARRAY),
            text(&Type::VARBIT_ARRAY),
            text(&Type::INET_ARRAY),
            text(&Type::CIDR_ARRAY),
            text(&Type::MACADDR_ARRAY),
            text(&Type::MACADDR8_ARRAY),
            text(&Type::MONEY_ARRAY),
            text(&Type::TS_VECTOR_ARRAY),
        ]
    }

    /// One line of the rendered file.
    fn line(out: &mut String, text: &str) {
        out.push_str(text);
        out.push('\n');
    }

    /// A word as a property name: `no-grant` is `noGrant`.
    fn camel(word: &str) -> String {
        let mut out = String::new();
        let mut upper = false;
        for c in word.chars() {
            if c == '-' {
                upper = true;
            } else if upper {
                out.extend(c.to_uppercase());
                upper = false;
            } else {
                out.push(c);
            }
        }
        out
    }

    /// A list of words as a TypeScript `const` and its type, and a reader that
    /// gives back the member a word is (never a cast).
    fn list(
        out: &mut String,
        type_name: &str,
        constant: &str,
        reader: &str,
        doc: &str,
        words: &[&str],
    ) {
        line(out, &format!("/** {doc} */"));
        line(out, &format!("export const {constant} = ["));
        for word in words {
            line(out, &format!("  \"{word}\","));
        }
        line(out, "] as const;");
        line(
            out,
            &format!("export type {type_name} = (typeof {constant})[number];"),
        );
        // Each word by name, so that code that says one writes a member, not
        // a string of its own.
        line(out, &format!("/** Each member of `{constant}` by name. */"));
        line(out, &format!("export const {type_name}Words = {{"));
        for word in words {
            line(out, &format!("  {}: \"{word}\",", camel(word)));
        }
        line(out, "} as const;");
        line(
            out,
            &format!("/** The member of `{constant}` that `word` is, or undefined. */"),
        );
        line(
            out,
            &format!("export function {reader}(word: unknown): {type_name} | undefined {{"),
        );
        line(
            out,
            &format!("  for (const member of {constant}) if (member === word) return member;"),
        );
        line(out, "  return undefined;");
        line(out, "}\n");
    }

    fn words_of<T: Copy>(all: &[T], word: impl Fn(T) -> &'static str) -> Vec<&'static str> {
        all.iter().copied().map(word).collect()
    }

    /// The text of `sdk/src/vocabulary.ts`.
    #[must_use]
    pub fn render() -> String {
        let mut out = String::new();
        out.push_str(
            "// GENERATED by crates/vibe/src/gateway/vocabulary.rs (docs/adr/0031). Do not edit:\n\
         // change the enums there and run\n\
         //   VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib vocabulary\n\
         // The words the host says to Application code, and the type numbers the SDK reads.\n\n",
        );
        list(
            &mut out,
            "RefusalReason",
            "REFUSAL_REASONS",
            "refusalReasonOf",
            "Why an operation was refused.",
            &words_of(Reason::ALL, Reason::word),
        );
        list(
            &mut out,
            "FailureKind",
            "FAILURE_KINDS",
            "failureKindOf",
            "What kind an operation's failure is.",
            &words_of(FailureKind::ALL, FailureKind::word),
        );
        list(
            &mut out,
            "LimitWord",
            "LIMIT_WORDS",
            "limitWordOf",
            "The bound a `limit` failure names.",
            &words_of(LimitWord::ALL, LimitWord::word),
        );
        list(
            &mut out,
            "ChangeKind",
            "CHANGE_KINDS",
            "changeKindOf",
            "What a change of the Change history was.",
            &words_of(ChangeKind::ALL, ChangeKind::word),
        );
        list(
            &mut out,
            "ChangeActor",
            "CHANGE_ACTORS",
            "changeActorOf",
            "Who made a change of the Change history.",
            &words_of(ChangeActor::ALL, ChangeActor::word),
        );
        list(
            &mut out,
            "StructureWord",
            "STRUCTURE_WORDS",
            "structureWordOf",
            "What a change of structure that changed data was.",
            &words_of(StructureWord::ALL, StructureWord::word),
        );
        list(
            &mut out,
            "OperationActor",
            "OPERATION_ACTORS",
            "operationActorOf",
            "Who an operation is made as.",
            &words_of(OperationActor::ALL, OperationActor::word),
        );
        list(
            &mut out,
            "StatementReason",
            "STATEMENT_REASONS",
            "statementReasonOf",
            "Why the statement check refused a statement.",
            &words_of(StatementReason::ALL, StatementReason::word),
        );
        list(
            &mut out,
            "ResourceKind",
            "RESOURCE_KINDS",
            "resourceKindOf",
            "The kinds of Resource there are.",
            &words_of(KindWord::ALL, KindWord::word),
        );
        list(
            &mut out,
            "AccessLevel",
            "ACCESS_LEVELS",
            "accessLevelOf",
            "The levels of Access a Grant gives and a Manifest declares.",
            &words_of(AccessWord::ALL, AccessWord::word),
        );
        list(
            &mut out,
            "KeyRule",
            "KEY_RULES",
            "keyRuleOf",
            "The rule of a Storage key an `invalid-key` failure names.",
            &words_of(KeyRule::ALL, KeyRule::word),
        );
        out.push_str(
            "/** The type numbers (Postgres's `pg_type.oid`) the SDK reads as more than text. */\n",
        );
        for (name, oid) in scalar_types() {
            line(&mut out, &format!("export const TYPE_{name} = {oid};"));
        }
        out.push_str(
        "\n/** Each array type read as an array: its number, and its element's (0: the elements stay text). */\nexport const ARRAY_TYPES: readonly (readonly [number, number])[] = [\n",
    );
        for (array, element) in array_types() {
            line(&mut out, &format!("  [{array}, {}],", element.unwrap_or(0)));
        }
        out.push_str("];\n");
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn path() -> std::path::PathBuf {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/src/vocabulary.ts")
        }

        #[test]
        fn the_sdks_vocabulary_is_what_the_enums_render() {
            let rendered = render();
            if std::env::var_os("VIBE_WRITE_VOCABULARY").is_some() {
                std::fs::write(path(), &rendered).unwrap();
                return;
            }
            let committed = std::fs::read_to_string(path())
            .unwrap_or_else(|_| panic!("sdk/src/vocabulary.ts is not there: run `VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib vocabulary`"));
            assert!(
                committed == rendered,
                "sdk/src/vocabulary.ts is not what gateway/vocabulary.rs renders: run `VIBE_WRITE_VOCABULARY=1 cargo test -p vibe --lib vocabulary`, then `node sdk/build.js`"
            );
        }

        #[test]
        fn no_word_is_written_twice_in_a_list() {
            for words in [
                words_of(Reason::ALL, Reason::word),
                words_of(FailureKind::ALL, FailureKind::word),
                words_of(LimitWord::ALL, LimitWord::word),
                words_of(StructureWord::ALL, StructureWord::word),
            ] {
                let mut sorted = words.clone();
                sorted.sort_unstable();
                sorted.dedup();
                assert_eq!(sorted.len(), words.len(), "{words:?}");
            }
            // A reason and a kind never share a word: an error's `code` is either.
            for reason in Reason::ALL {
                assert!(
                    FailureKind::ALL
                        .iter()
                        .all(|kind| kind.word() != reason.word()),
                    "{}",
                    reason.word()
                );
            }
        }

        #[test]
        fn the_hosts_own_enums_say_the_words_of_the_lists() {
            assert_eq!(resource_kinds(), words_of(KindWord::ALL, KindWord::word));
            assert_eq!(access_levels(), words_of(AccessWord::ALL, AccessWord::word));
            use crate::storage::key::Rule;
            for rule in [
                Rule::Empty,
                Rule::TooLong,
                Rule::TooDeep,
                Rule::EmptySegment,
                Rule::SegmentTooLong,
                Rule::DotSegment,
                Rule::Character,
                Rule::NotNfc,
                Rule::Reserved,
            ] {
                assert_eq!(KeyRule::from(rule).word(), rule.name());
            }
            for why in [
                crate::storage::Unreachable::Link,
                crate::storage::Unreachable::NotAFile,
                crate::storage::Unreachable::OtherFilesystem,
            ] {
                assert_eq!(UnreachableWord::from(why).word(), why.name());
            }
            assert_eq!(UnreachableWord::ALL.len(), 3);
        }

        /// The words of files this work does not own (the boundary's, which the
        /// gateway reads) are the enums' words: one test for each constant that
        /// is reachable. The runner's, which are literals in private functions,
        /// are read by `blackbox/tests/structure_facts.rs`.
        #[test]
        fn words_held_elsewhere_are_the_enums_words() {
            use super::super::{FailureKind, LimitWord, OperationActor, Reason};
            assert_eq!(crate::boundary::NO_REQUEST_REASON, Reason::NoRequest.word());
            assert_eq!(crate::boundary::WORD_CALLS, LimitWord::Calls.word());
            assert_eq!(crate::boundary::WORD_BYTES, LimitWord::Arguments.word());
            assert_eq!(crate::gateway::NO_REQUEST, Reason::NoRequest.word());
            assert_eq!(
                crate::gateway::WORD_PROGRAM,
                FailureKind::Unavailable.word()
            );
            assert_eq!(OperationActor::User.word(), "user");
        }

        /// An enum's serde word and its `word()` are one: the answer says the
        /// first, the log and the record the second.
        #[test]
        fn the_serde_word_of_every_variant_is_its_word() {
            use super::super::{FailureKind, LimitWord, OperationActor, Reason};
            fn same<T: serde::Serialize + Copy>(all: &[T], word: impl Fn(T) -> &'static str) {
                for item in all {
                    assert_eq!(
                        serde_json::to_value(item).ok(),
                        Some(serde_json::Value::String(word(*item).to_owned()))
                    );
                }
            }
            same(Reason::ALL, Reason::word);
            same(FailureKind::ALL, FailureKind::word);
            same(LimitWord::ALL, LimitWord::word);
            same(OperationActor::ALL, OperationActor::word);
            same(crate::check::Reason::ALL, crate::check::Reason::word);
        }

        #[test]
        fn the_words_of_a_change_of_structure_are_written_in_the_own_databases_schema() {
            let sql = include_str!("../own_db_schema.sql");
            for word in words_of(StructureWord::ALL, StructureWord::word) {
                assert!(
                    sql.contains(&format!("'{word}'")) || sql.contains(&format!("`{word}`")),
                    "own_db_schema.sql never says {word:?}"
                );
            }
        }

        /// The actors of a Change are the actors an operation is made as, and
        /// `migration`, which the own database's trigger function writes itself.
        #[test]
        fn the_actors_of_a_change_are_the_operation_actors_and_the_migration() {
            let mut want = words_of(OperationActor::ALL, OperationActor::word);
            want.push("migration");
            assert_eq!(words_of(ChangeActor::ALL, ChangeActor::word), want);
            let sql = include_str!("../own_db_schema.sql");
            assert!(
                sql.contains("'migration'"),
                "own_db_schema.sql never writes the actor 'migration'"
            );
        }

        #[test]
        fn the_scalar_types_are_the_ones_the_sdk_reads() {
            let numbers: Vec<u32> = scalar_types().into_iter().map(|(_, oid)| oid).collect();
            assert_eq!(numbers, [16, 21, 23, 26, 700, 701]);
        }
    }
}
