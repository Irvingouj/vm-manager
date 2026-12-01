//! A closed set of words is one enum, and a name with rules is one newtype
//! (AGENTS.md, Rust rule 28; docs/adr/0036). This reads the program's source
//! with `syn` (a tree, not text: `#[cfg(test)]` and `#[test]` items are
//! skipped by their attribute) and counts, per file, what is done by hand
//! where a type does it:
//!
//! - **a word function**: a function that returns `&'static str` (or an
//!   `Option` of it) and whose body is one `match` or `if` that gives a
//!   string literal for each case: an enum or a bool turned into a word by
//!   hand. A set of words is made by `words!` (`crates/vibe/src/words.rs`),
//!   which writes `word`, `of`, `ALL` and the serde rename from one literal;
//! - **a hand reader**: a `match` on a text whose arms are string literals
//!   (two or more), the way `of(&str)` was written for each set;
//! - **a word read by hand**: a text compared (`==`, `!=`) with a literal that
//!   is a word of a set (a `words!` enum, or `authz`'s `AccessLevel` and
//!   `Actor`), or a `match` arm that is one, outside the macro that defines
//!   the set. The words are read from the source, so a word added to a set
//!   is held at once. (A word written as a value, for a column name or a
//!   JSON key that happens to be spelt like one, is not counted: only the
//!   reading of a set by its words is.);
//! - **a name as a text**: a function with two or more parameters of a text
//!   type whose names are kinds of name (`application`, `resource`, `group`,
//!   `user`, `host`), where a transposed call compiles;
//! - **a validator called by hand**: `check_name`, `is_resource_name` or
//!   `is_group`, which are gone: the rule of a name is its type's one
//!   constructor (`ApplicationName`, `ResourceName`, `Group`), whose field is
//!   private.
//!
//! Each count has a table of the files that still have some, with a number,
//! and the number must be exact: more fails, a file not in the table that
//! has any fails, and fewer fails too until the number is lowered, so the
//! tables only shrink. Not read: vendored code, test code. Files only:
//! nothing is built.
#![expect(
    clippy::string_slice,
    clippy::collapsible_if,
    reason = "source text is sliced at positions found in that same text; nested `if`s that read as the rule they check"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprIf, ExprLit, ExprMatch, ImplItemFn, Item, ItemFn, ItemStruct, Lit, Pat,
    ReturnType, Stmt, Type,
};

mod support;
use support::{root, rust_files};

/// Files not read: none. The engine, the runner, `main.rs`, `boundary.rs`
/// and `tool/project_tools.rs` were skipped until ADR 0024's rewrite; they
/// are read like the rest since 2026-11-30.
const NOT_READ: [&str; 0] = [];

/// The files holding the definition of a set by hand, and why: `authz` cannot
/// use the macro of `vibe`.
const HAND_SETS: [(&str, &str); 1] = [(
    "crates/authz/src/lib.rs",
    "authz has no access to vibe's words! macro: AccessLevel and Actor give word, of, ALL and the serde rename by hand, pinned by unit tests",
)];

/// The kinds of name whose parameters are not to be two texts in a row.
const NAME_KINDS: [&str; 5] = ["application", "resource", "group", "user", "host"];

/// The validators that were the rule of a name before its type had it.
/// The names of parameters that hold an Application's, a Resource's or a Group's name.
const NAMED_TEXT: [&str; 6] = [
    "application",
    "resource",
    "group",
    "access",
    "kind",
    "level",
];

/// The names of fields that hold an Application's, a Resource's, a Group's or
/// a User's name or id.
const NAMED_FIELDS: [&str; 5] = ["application", "resource", "group", "user", "user_id"];

const OLD_VALIDATORS: [&str; 3] = ["check_name", "is_resource_name", "is_group"];

// ---------------------------------------------------------------------------
// The counts that remain, by file. Each has a reason; they only shrink.
// ---------------------------------------------------------------------------

/// Word functions that remain: an enum or a bool turned into a word by hand.
///
/// - `authz` 2: `AccessLevel::word` and `Actor::word`, held by `HAND_SETS`;
/// - `structure/standin.rs` 1: `action_words`, the SQL text of a referential
///   `Action` for a Drizzle definition (`SET NULL`, ...): a second word of
///   the same variant in another language, where `words!` gives one word a
///   variant (`Action`'s own are the catalog's codes).
///
/// (`tool/sharing.rs`'s `Change::path` was the fifth: it is now the
/// `ApiPath` of the change, built from the API's one table.
/// `dashboard/admin_pages.rs`'s `level_label` and `outcome_label` were two
/// more, a capitalized second spelling of the wire word: since 2026-11-30 a
/// page shows `theme::label(word)`, the word with its first letter capital,
/// the same bytes.)
const WORD_FUNCTIONS: &[(&str, usize)] = &[
    ("crates/authz/src/lib.rs", 2),
    ("crates/vibe/src/structure/standin.rs", 1),
];

/// Matches on a text with literal arms that remain, each a reader of a
/// grammar or of other people's words that is not a set of ours (4 files, 6),
/// each re-read on 2026-11-30 with what keeps it:
///
/// - `calendar.rs` 2: RFC 3339's `Z`/`z` and `+`/`-`, inside the one parser
///   of a timestamp's text. ADR 0039 keeps the calendar by hand: `time` 0.3
///   (read from source) holds years -9999..9999 and its `Rfc3339` writer
///   errors outside 0..9999, where `timestamptz` reaches year 294276;
/// - `log.rs` 1: the two events written whatever `VIBE_LOG` says
///   (`listening`, `log-level-unreadable`). The layer is handed the event's
///   name as text by `tracing` and decides there; `Listening` is a type of
///   `main.rs`, above every module, so `log` cannot name its `EVENT`, and
///   `structure_log.rs` requires each `EVENT` to be a literal written once;
/// - `storage/mod.rs` 1: a file extension to its content type. The table is
///   the contract's (blackbox/CONTRACT.md, "Content type without one given":
///   these 19 extensions, `application/octet-stream` for any other, `text/*`
///   with `charset=utf-8` where it says so); `mime_guess` (not a dependency)
///   maps hundreds more and writes no charset, so it would answer other
///   bytes (rule 13);
/// - `tool/data_loss.rs` 2: Postgres type names in the SQL parser's tree
///   (`pg_query`'s `TypeName.names`, `String` nodes: the crate has no enum
///   for a type), matched with the type's modifiers (`varchar` with and
///   without a length); a `words!` set of them would make `text` a word of a
///   set, which 38 other lines of the program write as a literal (`grep -rn
///   '"text"' crates/vibe/src`, 2026-11-30).
///
/// Gone since 2026-11-30: `config.rs` and `tool/browser.rs` (a URL scheme is
/// `scheme::Scheme::of`), `gateway/fetch.rs` and `outbound/request.rs`
/// (`http::Method` and `http::header`'s names), `own_db/history.rs` (the
/// `JsonType` set), `own_db/provision.rs` (`SqlState`'s constants),
/// `structure/catalogs.rs` (a catalog's boolean read by `executor::PgBool`),
/// `tool/local/rows.rs` (`pg_query::NodeEnum`) and `tool/mod.rs`
/// (`sign_in::SignInWay`, the set the API writes).
const HAND_READERS: &[(&str, usize)] = &[
    ("crates/vibe/src/calendar.rs", 2),
    ("crates/vibe/src/log.rs", 1),
    ("crates/vibe/src/storage/mod.rs", 1),
    ("crates/vibe/src/tool/data_loss.rs", 2),
];

/// Words of a set compared by hand that remain: none since 2026-11-30. The detector
/// does not count a list of a name and what a local binding or a field holds
/// (query pairs, form fields, connection parameters: `[("limit", args.limit)]`,
/// `("x", value.clone())`); a table of a word and anything else (a literal, a
/// variant, a call, `Some(..)`, a struct, `.into()` or `.to_owned()` of
/// those) is a hand map and is counted. `own_db/history.rs`'s `postgres`,
/// a value of Postgres's `IntervalStyle` setting, is no row any more: it is
/// not one of our sets' words, and the detector read it as one only while it
/// sat in a tuple; it is a `Setting` now.
///
/// The last six went on 2026-11-30: the URL schemes of `config.rs` and
/// `tool/browser.rs` are `scheme::Scheme`'s, the `host` header of
/// `outbound/request.rs` is `http::header::HOST`, the catalog's `t` is
/// `executor::PgBool`'s, the tool's sign-in words are `sign_in::SignInWay`'s
/// and the tool's sharing flags are `api::wire::ShareKind`'s (the
/// Dashboard's sharing form's set, moved below both).
const WORD_LITERALS: &[(&str, usize)] = &[];

/// Functions with two or more name parameters of a text type that remain:
/// none. (`usage.rs`'s `Usage::count(application, user)` was the last: the
/// request in flight holds its Application as an `ApplicationName` now.)
const NAME_PARAMETERS: &[(&str, usize)] = &[];

/// Functions with ONE text parameter named `application`, `resource`,
/// `group`, `access`, `kind` or `level`, in non-test code, that remain (10
/// files, 19). Every parameter that names the Application of a request in
/// flight is an `ApplicationName` since the closing pass of 2026-11-30
/// (`InFlight.application` and `Serving.application` are one, shared by an
/// `Arc`): the shares, the outbound limits, Storage's directory, bodies and
/// files, the gateway's calls, Logs, usage and the identity. What is left,
/// read from the bodies:
///
/// - `check.rs` 1: `kind_not_allowed(kind)` is the SQL parser's statement
///   kind (`SelectInto`, `InsertStmt`, ...), not a Resource's kind: a
///   coincidence of the parameter's name;
/// - `dashboard/admin_pages.rs` 2: `notice_html(.., group)` shows the Group as
///   the redirect's query carried it, which may not be a `Group` (the page
///   says what it was asked); `no_effect(group)` says whether a listed Group
///   (the wire view's text) breaks the rule of a `Group`, which is its job;
/// - `dashboard/pages.rs` 2: `refused` and `no_application` show the
///   Application name of the address as the request spelled it, before the
///   rule is applied: `switch` and `sharing` refuse on a timed-out or oversize
///   body before the name is checked, and the `404` page says
///   "No Application named <text>" for a text that is no name (the test
///   `refused(.., ODD, ..)` pins it);
/// - `gateway/args.rs` 1 (`target_of`), `gateway/mod.rs` 1
///   (`Refusal::log_unavailable`), `gateway/transaction.rs` 2 (the
///   transaction's `resource` and its place) and `gateway/wire.rs` 5
///   (`of_resource`, `log_unavailable_of`, `declared_lower` and the refusals
///   that name a Resource): the Resource as Application code named it, which
///   may be no name; the refusal repeats it as sent and `of_resource` is the
///   one that refuses it when it is none;
/// - `oidc/mod.rs` 1: `not_signed_in(application)` is the host label as the
///   request sent it, read by `signs_in_to` which refuses what is no name;
/// - `registry/mod.rs` 1: `Which::of_one(application)`, the constructor that
///   checks the text once;
/// - `storage/cursor.rs` 3: the cursor's MAC is over the bytes of the
///   resource name as written into the cursor (hash input: the bytes are the
///   contract).
///
/// (`tool/test_users.rs`'s `copy_grant` takes a `ResourceName` since the last
/// pass, 2026-11-30: 11 files and 20 before.)
///
/// None can be transposed with a second name (that is `NAME_PARAMETERS`).
const NAMED_TEXT_PARAMETERS: &[(&str, usize)] = &[
    ("crates/vibe/src/check.rs", 1),
    ("crates/vibe/src/dashboard/admin_pages.rs", 2),
    ("crates/vibe/src/dashboard/pages.rs", 2),
    ("crates/vibe/src/gateway/args.rs", 1),
    ("crates/vibe/src/gateway/mod.rs", 1),
    ("crates/vibe/src/gateway/transaction.rs", 2),
    ("crates/vibe/src/gateway/wire.rs", 5),
    ("crates/vibe/src/oidc/mod.rs", 1),
    ("crates/vibe/src/registry/mod.rs", 1),
    ("crates/vibe/src/storage/cursor.rs", 3),
];

/// Fields of text type named like an Application, a Resource, a Group or a
/// User that remain (22 files, 58 since the pass of 2026-11-30 that typed the
/// views; 24 files, 86 before it; 30 files, 103 before the closing pass).
///
/// Typed in that pass: the views a request's path or body names, so that
/// every value the server can hold in them passes the type's reader, and the
/// tool now checks what it reads (the same bytes on the wire): `NoGrant`,
/// `VersionView`, `GoneBackView`, `LocationChangedView`, `GrantSet`,
/// `GrantRevoked`, `GroupGrantsView`, `StructureView`,
/// `StorageStructureView` and `GrantBody` (`api/wire.rs`), `RemovedDeclaredBy`
/// (the registry's names, read with `ApplicationName::shaped`'s rule through
/// `application_name::shaped_member`), `ListChange`, `oplog::Pull.user`, the
/// gateway's `Asked.user`, the tool's outputs filled from a typed value
/// (`GoBackOutput`, `SwitchOutput`, `PullOutput`, `TestUsersGrant.resource`,
/// `DeployOutput`, `RequestOutput`, `ResetOutput`), `vibe request`'s
/// `Wanted.user` (the test User found in the file), `Pull`'s name, the local
/// run's control file (`ControlFile`, `Found`) and `storage.json`
/// (`StorageFileRead`, `StorageFileOnDisk`). What is left, each read again
/// on 2026-11-30:
///
/// - stored rows listed as written, which may break the rule because a row
///   made by hand is kept and listed (`ResourceName::from_stored`, called by
///   `resources/mod.rs` for every Resource loaded; `Group::from_stored`, by
///   `resources/read_back.rs` for every Grant; `registry::Named::OddUser` and
///   `OddGroup` for a list's entries): `api/wire.rs` 5 (`NamedView.user`,
///   `NamedView.group`, `AdminGrant.group`, `GrantView.group`,
///   `GroupGrantView.resource`), `api/applications.rs` 2 (`KeptView.user`
///   and `.group`, the same entries in the program's log). A typed view would
///   make the tool refuse an answer that lists such a row;
/// - request bodies the route refuses with its own reason after the body's
///   other refusals (`api/forms.rs` 3: `GrantIn.group`, `EntryIn.user`,
///   `EntryIn.group` become a type in `into_asked`, with `entry-bounds`); a
///   typed member would make serde refuse it first, as `malformed`;
/// - filters and forms as typed: `api/queries.rs` 6 (`LogParams`,
///   `LogQuery`: an admin's filter on the Operation log, which also holds
///   refused operations on a text that is no name, `oplog::Entry.resource`),
///   `dashboard/admin.rs` 5 (`ResourceParams`, `RevokeParams`, `GrantFields`,
///   `GrantRead`, `GroupField`: the text typed is shown again beside the
///   refusal of an invalid one, which a `Group` cannot hold) and
///   `dashboard/admin_pages.rs` 4 (`Typed`, the admin's filter as typed, and
///   `GrantForm.group`);
/// - history as written: `oplog.rs` 7 (`Entry.resource` as Application code
///   sent it, logged with that text when the operation is refused; `Filter`,
///   the filter above; `LoggedEntry`, read back from the log's columns),
///   `app_logs.rs` 1 (`EntryView.user`, read back from `user_id`),
///   `own_db/history.rs` 4 (the Change history's rows and key as recorded);
/// - the Resource a refusal names as Application code sent it:
///   `gateway/args.rs` 1, `gateway/transaction.rs` 2, `gateway/wire.rs` 1
///   (`Asked.resource`; the refusal repeats the text, which may be no name);
/// - `ingress.rs` 2: `Known.user` and `Answered.user`, the `user` of the
///   `request` record, one shape for every surface: `hosts::record` fills it
///   from `log::RequestFacts`, which holds the id as text because `log` is
///   above `user` in the module order (`module-map.md`: `log` is listed
///   before `user`, so it cannot name a `UserId`);
/// - the tool's arguments with no local parser and the outputs that echo
///   them (`tool/versions.rs` 2, `tool/logs.rs` 3, `tool/sharing.rs` 2,
///   `tool/local/mod.rs` 1 `RequestArgs.user`, `tool/wire.rs` 2
///   `VersionsOutput` and `ChangedOutput`): an invalid name is sent to the
///   server, whose path reader refuses it (`api/inputs.rs` `AppName::read`
///   gives `ApiError::NoApplication`, after the tool's own sign-in check), or
///   is looked up and refused as `no-such-test-user`; a clap `value_parser`
///   would end with clap's usage error (exit 2) before either, which changes
///   the exit code and the reason;
/// - `tool/local/dev.rs` 1: `Wanted.user`, the id as a command sent it to
///   `vibe dev`, looked up in its own test Users file and refused naming that
///   text (`run::no_such_test_user`);
/// - `tool/deploy.rs` 1: `PulledResource.resource`, a declared name as the
///   project's manifest wrote it, listed in the output even when it is no
///   name (`Again::Left`);
/// - `tool/wire.rs` 1: `TestUsersGrant.group`, the constant
///   `test_users::BUILDER`, a `&'static str` of the program's;
/// - `storage/directory.rs` 1: `MarkerFile.resource`, a file's text (a marker
///   naming a non-name must still read as "marked for another");
/// - `authz/src/lib.rs` 1: the authz crate holds no vibe type.
///
/// The count only shrinks.
///
/// `User.id` is a `UserId`, which `RequestHead.user_id` carries to the
/// engine; `User.groups` stays `Vec<String>`, the provider's texts, filled
/// only by `User::new(UserId, Vec<ProviderGroup>)` (a private marker field
/// stops a struct literal outside the module); the fields are named `id` and
/// `groups`, which this table does not scan for.
const NAMED_FIELDS_AS_TEXT: &[(&str, usize)] = &[
    ("crates/authz/src/lib.rs", 1),
    ("crates/vibe/src/api/applications.rs", 2),
    ("crates/vibe/src/api/forms.rs", 3),
    ("crates/vibe/src/api/queries.rs", 6),
    ("crates/vibe/src/api/wire.rs", 5),
    ("crates/vibe/src/app_logs.rs", 1),
    ("crates/vibe/src/dashboard/admin.rs", 5),
    ("crates/vibe/src/dashboard/admin_pages.rs", 4),
    ("crates/vibe/src/gateway/args.rs", 1),
    ("crates/vibe/src/gateway/transaction.rs", 2),
    ("crates/vibe/src/gateway/wire.rs", 1),
    ("crates/vibe/src/ingress.rs", 2),
    ("crates/vibe/src/oplog.rs", 7),
    ("crates/vibe/src/own_db/history.rs", 4),
    ("crates/vibe/src/storage/directory.rs", 1),
    ("crates/vibe/src/tool/deploy.rs", 1),
    ("crates/vibe/src/tool/local/dev.rs", 1),
    ("crates/vibe/src/tool/local/mod.rs", 1),
    ("crates/vibe/src/tool/logs.rs", 3),
    ("crates/vibe/src/tool/sharing.rs", 2),
    ("crates/vibe/src/tool/versions.rs", 2),
    ("crates/vibe/src/tool/wire.rs", 3),
];

// ---------------------------------------------------------------------------

fn is_test_attr(attr: &Attribute) -> bool {
    let path = attr.path();
    if path.is_ident("test") {
        return true;
    }
    if path.is_ident("cfg") {
        // Test code is `cfg(test)` or `cfg(all(test, ..))`; `cfg(any(test,
        // ..))` is compiled outside the tests too, and is read.
        let text: String = quote_tokens(attr).split_whitespace().collect();
        return text == "test" || text.starts_with("all(test");
    }
    false
}

fn quote_tokens(attr: &Attribute) -> String {
    match &attr.meta {
        syn::Meta::List(list) => list.tokens.to_string(),
        _ => String::new(),
    }
}

fn skipped(attrs: &[Attribute]) -> bool {
    attrs.iter().any(is_test_attr)
}

/// What a file holds.
#[derive(Default, Debug)]
struct Found {
    word_functions: usize,
    hand_readers: usize,
    word_literals: usize,
    /// The words found as literals, with their count (for the message).
    word_hits: BTreeMap<String, usize>,
    name_parameters: usize,
    /// The functions counted by `name_parameters`, for the message.
    name_functions: Vec<String>,
    /// Functions with a text parameter named like an Application, a Resource or a Group.
    named_text: usize,
    named_text_functions: Vec<String>,
    reader_arms: Vec<Vec<String>>,
    /// Fields of text type named like an Application, a Resource, a Group or a User.
    named_fields: usize,
    named_field_list: Vec<String>,
    old_validators: usize,
    /// `words!` sets: `(set, words)`.
    sets: Vec<(String, Vec<String>)>,
    /// Structs named like a name type that have a `pub` field.
    open_names: Vec<String>,
}

struct Reader<'w> {
    found: Found,
    words: &'w BTreeSet<String>,
}

/// Whether `expr` reads a local binding or a field (`limit`, `args.limit`,
/// `value.clone()`, `entry.error.as_deref()`, `&change.changed`): what a list
/// of keys and the values a variable holds is made of, not what a table of
/// words holds. A literal, a path with a `::` (a variant, a constant), a
/// call (`f(X)`, `Some(..)`), a struct and a method called on any of them
/// (`Level::Read.into()`, `"Read".to_owned()`) are not.
fn reads_binding(expr: &Expr) -> bool {
    match expr {
        Expr::Field(_) => true,
        Expr::Path(path) => {
            path.path.segments.len() == 1
                && path.path.segments.first().is_some_and(|s| {
                    s.ident
                        .to_string()
                        .starts_with(|c: char| c.is_lowercase() || c == '_')
                })
        }
        Expr::MethodCall(call) => reads_binding(&call.receiver),
        Expr::Paren(paren) => reads_binding(&paren.expr),
        Expr::Group(group) => reads_binding(&group.expr),
        Expr::Reference(reference) => reads_binding(&reference.expr),
        Expr::Unary(unary) => reads_binding(&unary.expr),
        Expr::Cast(cast) => reads_binding(&cast.expr),
        Expr::Index(index) => reads_binding(&index.expr),
        _ => false,
    }
}

/// Whether `expr` is what a table of words holds beside a word.
fn is_table_value(expr: &Expr) -> bool {
    !reads_binding(expr)
}

fn string_of(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Str(text),
            ..
        }) => Some(text.value()),
        Expr::Paren(paren) => string_of(&paren.expr),
        Expr::Group(group) => string_of(&group.expr),
        Expr::Reference(reference) => string_of(&reference.expr),
        // `== Some("x")`.
        Expr::Call(call) => match (&*call.func, call.args.first()) {
            (Expr::Path(path), Some(arg))
                if call.args.len() == 1
                    && path.path.segments.last().is_some_and(|s| s.ident == "Some") =>
            {
                string_of(arg)
            }
            _ => None,
        },
        _ => None,
    }
}

/// Whether a literal is a word and not a sentence: at most 32 bytes, at most
/// two spaces, none of the marks a sentence has. A function that gives a
/// sentence for each case is the text of an error or a stage, for a person
/// (`Display`'s job, rule 12), not a set of words.
fn is_word(text: &str) -> bool {
    text.len() <= 32
        && text.matches(' ').count() <= 2
        && !text.contains([',', ':', '(', '`', '"', ';'])
}

/// Whether `expr` gives a word: a string literal that is one, `Some("..")`,
/// or `None`.
fn gives_word(expr: &Expr) -> bool {
    if let Some(text) = string_of(expr) {
        return is_word(&text);
    }
    match expr {
        Expr::Call(call) => {
            let some = matches!(&*call.func, Expr::Path(p) if p.path.is_ident("Some"));
            some && call.args.len() == 1 && call.args.first().is_some_and(gives_word)
        }
        Expr::Path(path) => path.path.is_ident("None"),
        Expr::Block(block) => block_gives_word(&block.block),
        _ => false,
    }
}

fn block_gives_word(block: &syn::Block) -> bool {
    match block.stmts.as_slice() {
        [Stmt::Expr(expr, None)] => gives_word(expr),
        _ => false,
    }
}

fn returns_static_str(ret: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = ret else {
        return false;
    };
    fn is_static_str(ty: &Type) -> bool {
        match ty {
            Type::Reference(reference) => {
                reference
                    .lifetime
                    .as_ref()
                    .is_some_and(|l| l.ident == "static")
                    && matches!(&*reference.elem, Type::Path(p) if p.path.is_ident("str"))
            }
            Type::Path(path) => path.path.segments.last().is_some_and(|last| {
                last.ident == "Option"
                    && matches!(
                        &last.arguments,
                        syn::PathArguments::AngleBracketed(args)
                            if args.args.iter().any(|a| matches!(a, syn::GenericArgument::Type(t) if is_static_str(t)))
                    )
            }),
            _ => false,
        }
    }
    is_static_str(ty)
}

/// A function body that is one `match` or `if` giving a word for each case.
fn body_is_word_table(block: &syn::Block) -> bool {
    let [Stmt::Expr(expr, None)] = block.stmts.as_slice() else {
        return false;
    };
    expr_is_word_table(expr)
}

fn expr_is_word_table(expr: &Expr) -> bool {
    match expr {
        Expr::Match(m) => {
            !m.arms.is_empty()
                && m.arms.iter().all(|arm| pattern_is_plain(&arm.pat))
                && m.arms
                    .iter()
                    .all(|arm| gives_word(&arm.body) || expr_is_word_table(&arm.body))
        }
        Expr::If(i) => if_is_word_table(i),
        Expr::Block(b) => body_is_word_table(&b.block),
        _ => false,
    }
}

fn if_is_word_table(i: &ExprIf) -> bool {
    block_gives_word(&i.then_branch)
        && match &i.else_branch {
            Some((_, other)) => match &**other {
                Expr::If(next) => if_is_word_table(next),
                Expr::Block(b) => block_gives_word(&b.block),
                _ => false,
            },
            None => false,
        }
}

/// A pattern with no payload: a path (a unit variant, a constant), a
/// literal, `_`, or an or of them. A variant that carries something (a
/// `Refusal { .. }`, a `Failed(_)`) is a type with a method that says its
/// word, which AGENTS.md rule 12 asks for, not a set of words.
fn pattern_is_plain(pat: &Pat) -> bool {
    match pat {
        Pat::Path(_) | Pat::Lit(_) | Pat::Wild(_) | Pat::Range(_) => true,
        Pat::Ident(ident) => ident.subpat.is_none(),
        Pat::Or(or) => or.cases.iter().all(pattern_is_plain),
        Pat::Reference(r) => pattern_is_plain(&r.pat),
        _ => false,
    }
}

fn pattern_literals(pat: &Pat) -> usize {
    pattern_strings(pat).len()
}

fn pattern_strings(pat: &Pat) -> Vec<String> {
    match pat {
        Pat::Lit(lit) => match &lit.lit {
            Lit::Str(text) => vec![text.value()],
            _ => Vec::new(),
        },
        Pat::Or(or) => or.cases.iter().flat_map(pattern_strings).collect(),
        Pat::Reference(r) => pattern_strings(&r.pat),
        // `Some("x")`, `Ok("x")`, `(Some("x"), _)`, `["x", ..]`.
        Pat::TupleStruct(t) => t.elems.iter().flat_map(pattern_strings).collect(),
        Pat::Tuple(t) => t.elems.iter().flat_map(pattern_strings).collect(),
        Pat::Slice(t) => t.elems.iter().flat_map(pattern_strings).collect(),
        Pat::Paren(p) => pattern_strings(&p.pat),
        _ => Vec::new(),
    }
}

fn is_text_type(ty: &Type) -> bool {
    match ty {
        Type::Reference(reference) => is_text_type(&reference.elem),
        Type::Path(path) => path.path.segments.last().is_some_and(|last| {
            if last.ident == "String" || last.ident == "str" {
                return true;
            }
            // `Option<&str>`, `Cow<str>`, `Arc<str>`, `Box<str>`.
            if matches!(
                last.ident.to_string().as_str(),
                "Option" | "Cow" | "Arc" | "Box" | "Rc"
            ) && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            {
                return args.args.iter().any(|arg| match arg {
                    syn::GenericArgument::Type(inner) => is_text_type(inner),
                    _ => false,
                });
            }
            false
        }),
        // `impl AsRef<str>`, `impl Into<String>`.
        Type::ImplTrait(imp) => imp.bounds.iter().any(|bound| match bound {
            syn::TypeParamBound::Trait(t) => t.path.segments.last().is_some_and(|last| {
                matches!(last.ident.to_string().as_str(), "AsRef" | "Into")
                    && matches!(&last.arguments, syn::PathArguments::AngleBracketed(args)
                        if args.args.iter().any(|a| matches!(a, syn::GenericArgument::Type(t) if is_text_type(t))))
            }),
            _ => false,
        }),
        _ => false,
    }
}

impl Reader<'_> {
    fn function(&mut self, attrs: &[Attribute], sig: &syn::Signature, block: &syn::Block) -> bool {
        if skipped(attrs) {
            return false;
        }
        if returns_static_str(&sig.output) && body_is_word_table(block) {
            self.found.word_functions += 1;
        }
        let names = sig
            .inputs
            .iter()
            .filter_map(|input| match input {
                syn::FnArg::Typed(typed) => match &*typed.pat {
                    Pat::Ident(ident) if is_text_type(&typed.ty) => {
                        let name = ident.ident.to_string();
                        NAME_KINDS.contains(&name.as_str()).then_some(name)
                    }
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .count();
        if names >= 2 {
            self.found.name_parameters += 1;
            self.found.name_functions.push(sig.ident.to_string());
        }
        let one = sig.inputs.iter().any(|input| match input {
            syn::FnArg::Typed(typed) => match &*typed.pat {
                Pat::Ident(ident) => {
                    is_text_type(&typed.ty)
                        && NAMED_TEXT.contains(&ident.ident.to_string().as_str())
                }
                _ => false,
            },
            syn::FnArg::Receiver(_) => false,
        });
        if one {
            self.found.named_text += 1;
            self.found.named_text_functions.push(sig.ident.to_string());
        }
        true
    }
}

impl<'ast> Visit<'ast> for Reader<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs: &[Attribute] = match item {
            Item::Mod(m) => &m.attrs,
            Item::Fn(f) => &f.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Struct(s) => &s.attrs,
            Item::Enum(e) => &e.attrs,
            Item::Const(c) => &c.attrs,
            Item::Static(s) => &s.attrs,
            Item::Trait(t) => &t.attrs,
            Item::Use(u) => &u.attrs,
            Item::Macro(m) => &m.attrs,
            _ => &[],
        };
        if skipped(attrs) {
            return;
        }
        if let Item::Macro(mac) = item {
            self.macro_item(&mac.mac);
            return;
        }
        if let Item::Struct(s) = item {
            self.structure(s);
        }
        visit::visit_item(self, item);
    }

    fn visit_item_fn(&mut self, f: &'ast ItemFn) {
        if self.function(&f.attrs, &f.sig, &f.block) {
            visit::visit_item_fn(self, f);
        }
    }

    fn visit_impl_item_fn(&mut self, f: &'ast ImplItemFn) {
        if self.function(&f.attrs, &f.sig, &f.block) {
            visit::visit_impl_item_fn(self, f);
        }
    }

    fn visit_expr_match(&mut self, m: &'ast ExprMatch) {
        let literal_arms: usize = m.arms.iter().map(|arm| pattern_literals(&arm.pat)).sum();
        if literal_arms >= 2 {
            self.found.hand_readers += 1;
            self.found.reader_arms.push(
                m.arms
                    .iter()
                    .flat_map(|arm| pattern_strings(&arm.pat))
                    .collect(),
            );
        }
        for arm in &m.arms {
            for value in pattern_strings(&arm.pat) {
                self.word(&value);
            }
        }
        visit::visit_expr_match(self, m);
    }

    fn visit_expr_binary(&mut self, binary: &'ast syn::ExprBinary) {
        if matches!(binary.op, syn::BinOp::Eq(_) | syn::BinOp::Ne(_)) {
            for side in [&*binary.left, &*binary.right] {
                if let Some(value) = string_of(side) {
                    self.word(&value);
                }
            }
        }
        visit::visit_expr_binary(self, binary);
    }

    /// `if let Some("x") = ..`, `while let ..`.
    fn visit_expr_let(&mut self, expr: &'ast syn::ExprLet) {
        for value in pattern_strings(&expr.pat) {
            self.word(&value);
        }
        visit::visit_expr_let(self, expr);
    }

    /// `x.starts_with("w")`, `.contains("w")`, `.eq_ignore_ascii_case("w")`.
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if matches!(
            method.as_str(),
            "starts_with" | "ends_with" | "contains" | "eq_ignore_ascii_case" | "eq"
        ) {
            for arg in &call.args {
                if let Some(value) = string_of(arg) {
                    self.word(&value);
                }
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    /// `[("read", ..), ("write", ..)]`: a table of a word and its label.
    fn visit_expr_array(&mut self, array: &'ast syn::ExprArray) {
        for element in &array.elems {
            if let Expr::Tuple(tuple) = element {
                // A table of a word and its value or label: what follows the
                // word is a literal or a path (`("read", Level::Read)`). A
                // list of a name and what a variable holds
                // (`("limit", args.limit)`: query pairs, form fields, a
                // connection's parameters) is a list of keys, not a set's
                // words, and is not counted.
                if !tuple.elems.iter().skip(1).any(is_table_value) {
                    continue;
                }
                for part in &tuple.elems {
                    if let Some(value) = string_of(part) {
                        self.word(&value);
                    }
                }
            }
        }
        visit::visit_expr_array(self, array);
    }

    /// `matches!(x, Some("w") | None)`.
    fn visit_expr_macro(&mut self, expr: &'ast syn::ExprMacro) {
        if expr.mac.path.is_ident("matches") {
            let parsed = expr
                .mac
                .parse_body_with(|input: syn::parse::ParseStream<'_>| {
                    let _subject: Expr = input.parse()?;
                    let _comma: syn::Token![,] = input.parse()?;
                    Pat::parse_multi_with_leading_vert(input)
                });
            if let Ok(pat) = parsed {
                for value in pattern_strings(&pat) {
                    self.word(&value);
                }
                let strings = pattern_strings(&pat).len();
                if strings >= 2 {
                    self.found.hand_readers += 1;
                    self.found.reader_arms.push(pattern_strings(&pat));
                }
            }
        }
        visit::visit_expr_macro(self, expr);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            if let Some(last) = path.path.segments.last() {
                if OLD_VALIDATORS.contains(&last.ident.to_string().as_str()) {
                    self.found.old_validators += 1;
                }
            }
        }
        visit::visit_expr_call(self, call);
    }
}

impl Reader<'_> {
    /// A text compared with `value`: counted when it is a word of a set.
    fn word(&mut self, value: &str) {
        if !value.is_empty() && self.words.contains(value) {
            self.found.word_literals += 1;
            *self.found.word_hits.entry(value.to_owned()).or_default() += 1;
        }
    }

    fn macro_item(&mut self, mac: &syn::Macro) {
        if !mac.path.is_ident("words") {
            return;
        }
        if let Ok(set) = mac.parse_body::<WordsSet>() {
            self.found.sets.push((set.name, set.words));
        }
    }

    fn structure(&mut self, s: &ItemStruct) {
        if let syn::Fields::Named(fields) = &s.fields {
            for field in &fields.named {
                if let Some(ident) = &field.ident
                    && is_text_type(&field.ty)
                    && NAMED_FIELDS.contains(&ident.to_string().as_str())
                {
                    self.found.named_fields += 1;
                    self.found
                        .named_field_list
                        .push(format!("{}.{ident}", s.ident));
                }
            }
        }
        let name = s.ident.to_string();
        if matches!(name.as_str(), "ApplicationName" | "ResourceName" | "Group") {
            let open = match &s.fields {
                syn::Fields::Unnamed(fields) => fields
                    .unnamed
                    .iter()
                    .any(|f| !matches!(f.vis, syn::Visibility::Inherited)),
                syn::Fields::Named(fields) => fields
                    .named
                    .iter()
                    .any(|f| !matches!(f.vis, syn::Visibility::Inherited)),
                syn::Fields::Unit => false,
            };
            if open {
                self.found.open_names.push(name);
            }
        }
    }
}

/// The body of one `words!` invocation: `Name { Variant => "word", .. }`.
struct WordsSet {
    name: String,
    words: Vec<String>,
}

impl syn::parse::Parse for WordsSet {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        input.call(Attribute::parse_outer)?;
        let name: syn::Ident = input.parse()?;
        let body;
        syn::braced!(body in input);
        let mut words = Vec::new();
        while !body.is_empty() {
            body.call(Attribute::parse_outer)?;
            let _variant: syn::Ident = body.parse()?;
            body.parse::<syn::Token![=>]>()?;
            let word: syn::LitStr = body.parse()?;
            words.push(word.value());
            if body.peek(syn::Token![,]) {
                body.parse::<syn::Token![,]>()?;
            }
        }
        Ok(Self {
            name: name.to_string(),
            words,
        })
    }
}

/// The words of the sets `authz` writes by hand: the `serde(rename = "..")`
/// of `AccessLevel` and `Actor`.
fn hand_set_words(file: &syn::File) -> Vec<(String, Vec<String>)> {
    let mut sets = Vec::new();
    for item in &file.items {
        if let Item::Enum(e) = item {
            let mut words = Vec::new();
            for variant in &e.variants {
                for attr in &variant.attrs {
                    if attr.path().is_ident("serde") {
                        let text = quote_tokens(attr);
                        if let Some(start) = text.find('"') {
                            if let Some(end) = text[start + 1..].find('"') {
                                words.push(text[start + 1..start + 1 + end].to_owned());
                            }
                        }
                    }
                }
            }
            if !words.is_empty() {
                sets.push((e.ident.to_string(), words));
            }
        }
    }
    sets
}

/// The files whose `mod x;` line carries `#[cfg(test)]`, as shown paths.
fn files_declared_under_cfg_test(files: &[std::path::PathBuf]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        found.extend(test_modules(&text, file));
    }
    found
}

fn test_modules(text: &str, file: &std::path::Path) -> Vec<String> {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let Some(parent) = file.parent() else {
        return Vec::new();
    };
    let folder = if matches!(stem, "mod" | "lib" | "main") {
        parent.to_path_buf()
    } else {
        parent.join(stem)
    };
    let mut out = Vec::new();
    let mut under_test = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("#[") {
            let compact: String = line.split_whitespace().collect();
            if compact == "#[cfg(test)]" || compact.starts_with("#[cfg(all(test") {
                under_test = true;
            }
            continue;
        }
        if under_test {
            let rest = line
                .strip_prefix("pub(crate) ")
                .or_else(|| line.strip_prefix("pub "))
                .unwrap_or(line);
            if let Some(name) = rest.strip_prefix("mod ").and_then(|r| r.strip_suffix(';')) {
                for candidate in [
                    folder.join(format!("{name}.rs")),
                    folder.join(name).join("mod.rs"),
                ] {
                    let shown = candidate
                        .strip_prefix(root())
                        .ok()
                        .and_then(|p| p.to_str())
                        .map(|p| p.replace('\\', "/"));
                    if let Some(shown) = shown {
                        out.push(shown);
                    }
                }
            }
        }
        under_test = false;
    }
    out
}

fn read_sources() -> Vec<(String, syn::File)> {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
        "crates/authz/src",
    ] {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    let test_files = files_declared_under_cfg_test(&files);
    let mut parsed = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if NOT_READ.iter().any(|skip| shown.starts_with(skip)) {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        // A file is test code when its `mod` line carries `#[cfg(test)]`
        // (`api/routes_tests.rs`), not when its name says so.
        if test_files.contains(&shown) {
            continue;
        }
        let tree = syn::parse_file(&text).unwrap_or_else(|e| panic!("{shown}: {e}"));
        parsed.push((shown, tree));
    }
    assert!(
        parsed.len() > 80,
        "the source was not found: {}",
        parsed.len()
    );
    parsed
}

fn read(file: &syn::File, words: &BTreeSet<String>) -> Found {
    let mut reader = Reader {
        found: Found::default(),
        words,
    };
    reader.visit_file(file);
    reader.found
}

/// Every set of words, by name, with its words and the file that defines it.
fn all_sets(parsed: &[(String, syn::File)]) -> Vec<(String, String, Vec<String>)> {
    let empty = BTreeSet::new();
    let mut sets = Vec::new();
    for (file, tree) in parsed {
        for (name, words) in read(tree, &empty).sets {
            sets.push((file.clone(), name, words));
        }
        if HAND_SETS.iter().any(|(home, _)| home == file) {
            for (name, words) in hand_set_words(tree) {
                sets.push((file.clone(), name, words));
            }
        }
    }
    sets
}

/// Checks `found` (a count a file) against `allowed`, both ways.
fn hold(what: &str, advice: &str, found: &BTreeMap<String, usize>, allowed: &[(&str, usize)]) {
    let allowed: BTreeMap<&str, usize> = allowed.iter().copied().collect();
    let mut wrong = Vec::new();
    for (file, has) in found {
        let may = allowed.get(file.as_str()).copied().unwrap_or(0);
        if *has > may {
            wrong.push(format!(
                "{file} has {has} of {what}; {may} allowed. {advice}"
            ));
        }
    }
    for (file, may) in allowed {
        let has = found.get(file).copied().unwrap_or(0);
        if has < may {
            wrong.push(format!(
                "{file} now has {has} of {what}, and this test allows {may}: lower the number \
                 (the list only shrinks)."
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The words of every set, to be matched against literals.
fn words_of(sets: &[(String, String, Vec<String>)]) -> BTreeSet<String> {
    sets.iter()
        .flat_map(|(_, _, words)| words.iter().cloned())
        .collect()
}

/// A count per file of what `count` takes from each file's `Found`.
fn counts(
    parsed: &[(String, syn::File)],
    words: &BTreeSet<String>,
    count: impl Fn(&Found) -> usize,
) -> BTreeMap<String, usize> {
    let mut by_file = BTreeMap::new();
    for (file, tree) in parsed {
        let found = read(tree, words);
        let n = count(&found);
        if n > 0 {
            by_file.insert(file.clone(), n);
        }
    }
    by_file
}

/// The literals of the sets' own definitions are not counted: a `words!`
/// invocation is a macro, which `syn` leaves as tokens, and `authz`'s
/// hand sets are held apart.
fn literal_counts(
    parsed: &[(String, syn::File)],
    words: &BTreeSet<String>,
) -> BTreeMap<String, usize> {
    let mut by_file = counts(parsed, words, |f| f.word_literals);
    if std::env::var_os("VIBE_VALUES_LIST").is_some() {
        for (file, tree) in parsed {
            let hits = read(tree, words).word_hits;
            if !hits.is_empty() {
                eprintln!("LITERALS {file}: {hits:?}");
            }
        }
    }
    for (home, _) in HAND_SETS {
        by_file.remove(home);
    }
    by_file
}

#[test]
fn every_set_of_words_is_one_enum_written_once() {
    let parsed = read_sources();
    let sets = all_sets(&parsed);
    assert!(sets.len() >= 10, "the sets were not found: {}", sets.len());
    // A set's name is its own: two enums of one name in two modules would be
    // the same set written twice, unless the words differ.
    let mut by_name: BTreeMap<&str, Vec<(&str, &Vec<String>)>> = BTreeMap::new();
    for (file, name, words) in &sets {
        by_name.entry(name).or_default().push((file, words));
    }
    for (name, homes) in by_name {
        if let [first, rest @ ..] = homes.as_slice() {
            for other in rest {
                assert!(
                    first.1 != other.1,
                    "the set {name} is written twice, with the same words: {} and {}. Define it once, in the lowest module that needs it.",
                    first.0,
                    other.0
                );
            }
        }
    }
    // The same words, as a set, under two names: the access level three times
    // was the case that began this.
    let mut by_words: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for (file, name, words) in &sets {
        let mut sorted = words.clone();
        sorted.sort();
        by_words
            .entry(sorted)
            .or_default()
            .push(format!("{name} ({file})"));
    }
    for (words, homes) in by_words {
        assert!(
            homes.len() == 1,
            "the words {words:?} are one set written {} times: {}",
            homes.len(),
            homes.join(", ")
        );
    }
}

#[test]
fn no_word_function_is_written_by_hand() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    hold(
        "functions that turn an enum or a bool into a word",
        "Make the set with `words!` (crates/vibe/src/words.rs): the word, its reader and the serde rename come from one literal.",
        &counts(&parsed, &words, |f| f.word_functions),
        WORD_FUNCTIONS,
    );
}

#[test]
fn no_set_of_words_is_read_by_a_match_on_text() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    if std::env::var_os("VIBE_VALUES_LIST").is_some() {
        for (file, tree) in &parsed {
            for arms in read(tree, &words).reader_arms {
                eprintln!("READER {file}: {arms:?}");
            }
        }
    }
    hold(
        "matches on a text with literal arms",
        "A set of words is read by its `of` (made by `words!`), a command-line value by clap's value parser over the same list.",
        &counts(&parsed, &words, |f| f.hand_readers),
        HAND_READERS,
    );
}

#[test]
fn no_word_of_a_set_is_written_as_a_literal_in_code() {
    let parsed = read_sources();
    let sets = all_sets(&parsed);
    let words = words_of(&sets);
    hold(
        "string literals that are a word of a set",
        "Hold the enum and say `.word()` at the edge; a literal beside the set is a copy that nothing ties to it.",
        &literal_counts(&parsed, &words),
        WORD_LITERALS,
    );
}

#[test]
fn no_function_takes_two_names_as_texts() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    if std::env::var_os("VIBE_VALUES_LIST").is_some() {
        for (file, tree) in &parsed {
            let found = read(tree, &words);
            if !found.name_functions.is_empty() {
                eprintln!("NAMES {file}: {:?}", found.name_functions);
            }
        }
    }
    if std::env::var_os("VIBE_VALUES_LIST").is_some() {
        for (file, tree) in &parsed {
            let found = read(tree, &words);
            if !found.named_text_functions.is_empty() {
                eprintln!("NAMEDTEXT {file}: {:?}", found.named_text_functions);
            }
        }
    }
    hold(
        "functions with two or more name parameters of a text type",
        "Take `ApplicationName`, `ResourceName` or `Group`, or a struct: a transposed call must not compile.",
        &counts(&parsed, &words, |f| f.name_parameters),
        NAME_PARAMETERS,
    );
}

#[test]
fn a_function_with_one_name_as_text_is_counted() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    hold(
        "functions with a text parameter named application, resource or group",
        "Take `ApplicationName`, `ResourceName` or `Group`; bind it to SQL with `as_str()` at the call.",
        &counts(&parsed, &words, |f| f.named_text),
        NAMED_TEXT_PARAMETERS,
    );
}

#[test]
fn a_field_with_a_name_as_text_is_counted() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    if std::env::var_os("VIBE_VALUES_LIST").is_some() {
        for (file, tree) in &parsed {
            let found = read(tree, &words);
            if !found.named_field_list.is_empty() {
                eprintln!("NAMEDFIELD {file}: {:?}", found.named_field_list);
            }
        }
    }
    hold(
        "fields of text type named application, resource, group, user or user_id",
        "Hold `ApplicationName`, `ResourceName`, `Group` or `UserId`.",
        &counts(&parsed, &words, |f| f.named_fields),
        NAMED_FIELDS_AS_TEXT,
    );
}

#[test]
fn the_rule_of_a_name_is_its_types_constructor() {
    let parsed = read_sources();
    let words = BTreeSet::new();
    let called = counts(&parsed, &words, |f| f.old_validators);
    assert!(
        called.is_empty(),
        "check_name, is_resource_name and is_group are gone: a name is made by ApplicationName::new / ::shaped, ResourceName::new, Group::new. Called in {called:?}"
    );
    for (file, tree) in &parsed {
        let found = read(tree, &words);
        assert!(
            found.open_names.is_empty(),
            "{file}: the field of {:?} is not private: a value of the type must be a name that passed its constructor",
            found.open_names
        );
    }
    // The three types exist, each once.
    for (name, home) in [
        ("ApplicationName", "crates/protocol/src/application_name.rs"),
        ("ResourceName", "crates/vibe/src/resource_name.rs"),
        ("Group", "crates/vibe/src/resource_name.rs"),
    ] {
        let homes: Vec<&String> = parsed
            .iter()
            .filter(|(_, tree)| {
                tree.items
                    .iter()
                    .any(|item| matches!(item, Item::Struct(s) if s.ident == name))
            })
            .map(|(file, _)| file)
            .collect();
        assert!(
            homes.iter().any(|file| file.as_str() == home),
            "{name} is not defined in {home}: {homes:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The detectors, each held by a sample.
// ---------------------------------------------------------------------------

fn found_in(code: &str, words: &[&str]) -> Found {
    let tree = syn::parse_file(code).unwrap();
    let words: BTreeSet<String> = words.iter().map(|w| (*w).to_owned()).collect();
    read(&tree, &words)
}

#[test]
fn a_word_function_is_found() {
    let by_match = "enum E { A, B } impl E { fn word(self) -> &'static str { match self { E::A => \"a\", E::B => \"b\" } } }";
    assert_eq!(found_in(by_match, &[]).word_functions, 1);
    let by_if = "fn word(on: bool) -> &'static str { if on { \"on\" } else { \"off\" } }";
    assert_eq!(found_in(by_if, &[]).word_functions, 1);
    let optional =
        "fn word(x: u8) -> Option<&'static str> { match x { 0 => Some(\"zero\"), _ => None } }";
    assert_eq!(found_in(optional, &[]).word_functions, 1);
    let nested = "fn word(x: u8) -> &'static str { match x { 0 => { \"zero\" } 1 => match 2 { _ => \"one\" }, _ => \"many\" } }";
    assert_eq!(found_in(nested, &[]).word_functions, 1);
    // Not a word table: a computed text, or one case alone.
    let sentences = "fn word(x: u8) -> &'static str { match x { 0 => \"the shared database did not answer in time, so it was ended\", _ => \"no\" } }";
    assert_eq!(found_in(sentences, &[]).word_functions, 0);
    let computed = "fn word(x: u8) -> &'static str { match x { 0 => \"zero\", _ => other() } }";
    assert_eq!(found_in(computed, &[]).word_functions, 0);
    let plain = "fn word() -> &'static str { \"one\" }";
    assert_eq!(found_in(plain, &[]).word_functions, 0);
    let owned = "fn word(x: u8) -> String { match x { 0 => \"a\".into(), _ => \"b\".into() } }";
    assert_eq!(found_in(owned, &[]).word_functions, 0);
    let in_test = "#[cfg(test)] mod t { fn word(x: u8) -> &'static str { match x { 0 => \"a\", _ => \"b\" } } }";
    assert_eq!(found_in(in_test, &[]).word_functions, 0);
}

#[test]
fn a_hand_reader_is_found() {
    let reader = "fn of(s: &str) -> Option<u8> { match s { \"a\" => Some(1), \"b\" => Some(2), _ => None } }";
    assert_eq!(found_in(reader, &[]).hand_readers, 1);
    let or = "fn of(s: &str) -> bool { match s { \"a\" | \"b\" => true, _ => false } }";
    assert_eq!(found_in(or, &[]).hand_readers, 1);
    let one = "fn of(s: &str) -> bool { match s { \"a\" => true, _ => false } }";
    assert_eq!(found_in(one, &[]).hand_readers, 0);
    let numbers = "fn of(s: u8) -> bool { match s { 1 => true, 2 => true, _ => false } }";
    assert_eq!(found_in(numbers, &[]).hand_readers, 0);
}

#[test]
fn a_word_literal_is_found() {
    let code = "fn f(x: &str) -> bool { let y = \"read\"; x == \"write\" || \"other\" != x }";
    assert_eq!(found_in(code, &["read", "write", "other"]).word_literals, 2);
    let arm = "fn f(x: &str) -> u8 { match x { \"read\" | \"nope\" => 1, _ => 0 } }";
    assert_eq!(found_in(arm, &["read"]).word_literals, 1);
    let empty = "fn f(x: &str) -> bool { x == \"\" }";
    assert_eq!(found_in(empty, &[""]).word_literals, 0);
    let in_test = "#[test] fn f() { assert_eq!(\"read\", \"read\"); }";
    assert_eq!(found_in(in_test, &["read"]).word_literals, 0);
}

#[test]
fn two_names_as_texts_are_found() {
    let two = "fn f(application: &str, resource: &str) {}";
    assert_eq!(found_in(two, &[]).name_parameters, 1);
    let owned = "fn f(user: String, group: &String) {}";
    assert_eq!(found_in(owned, &[]).name_parameters, 1);
    let one = "fn f(application: &str, number: u64) {}";
    assert_eq!(found_in(one, &[]).name_parameters, 0);
    let typed = "fn f(application: &ApplicationName, resource: &ResourceName) {}";
    assert_eq!(found_in(typed, &[]).name_parameters, 0);
    let method = "impl S { fn f(&self, host: &str, group: &str) {} }";
    assert_eq!(found_in(method, &[]).name_parameters, 1);
}

#[test]
fn one_name_as_text_is_found() {
    let one = "fn f(application: &str, n: u64) {}";
    assert_eq!(found_in(one, &[]).named_text, 1);
    let owned = "impl S { fn f(&self, group: String) {} }";
    assert_eq!(found_in(owned, &[]).named_text, 1);
    let typed = "fn f(application: &ApplicationName) {}";
    assert_eq!(found_in(typed, &[]).named_text, 0);
    let other = "fn f(label: &str) {}";
    assert_eq!(found_in(other, &[]).named_text, 0);
    let test_only = "#[cfg(test)] fn f(resource: &str) {}";
    assert_eq!(found_in(test_only, &[]).named_text, 0);
}

#[test]
fn the_holes_of_the_reader_are_closed() {
    let words = ["read", "write"];
    // A word inside `Some(..)`, a tuple, `if let`, `matches!`.
    let some = "fn f(x: Option<&str>) -> bool { match x { Some(\"read\") => true, _ => false } }";
    assert_eq!(found_in(some, &words).word_literals, 1);
    let tuple =
        "fn f(x: (&str, u8)) -> u8 { match x { (\"read\", _) => 1, (\"write\", _) => 2, _ => 0 } }";
    let found = found_in(tuple, &words);
    assert_eq!((found.word_literals, found.hand_readers), (2, 1));
    let if_let = "fn f(x: Option<&str>) { if let Some(\"read\") = x {} }";
    assert_eq!(found_in(if_let, &words).word_literals, 1);
    let matched = "fn f(x: &str) -> bool { matches!(x, \"read\" | \"write\") }";
    let found = found_in(matched, &words);
    assert_eq!((found.word_literals, found.hand_readers), (2, 1));
    // `== Some("x")` and the string methods.
    let eq = "fn f(x: Option<&str>) -> bool { x == Some(\"read\") }";
    assert_eq!(found_in(eq, &words).word_literals, 1);
    let methods = "fn f(x: &str) -> bool { x.starts_with(\"read\") || x.contains(\"write\") || x.eq_ignore_ascii_case(\"read\") }";
    assert_eq!(found_in(methods, &words).word_literals, 3);
    // A table of a word and its label.
    let table = "const T: [(&str, &str); 2] = [(\"read\", \"Read\"), (\"write\", \"Write\")];";
    assert_eq!(found_in(table, &words).word_literals, 2);
    // A table of a word and what is not a binding is a hand map, however the
    // value is written; a list of a name and what a binding holds is not.
    let counted = [
        "[(\"read\", Level::Read as fn() -> u8), (\"write\", Level::Write)]",
        "[(\"read\", Level::Read.into())]",
        "[(\"read\", Some(Level::Read))]",
        "[(\"read\", f(X))]",
        "[(\"read\", \"Read\".to_owned())]",
        "[(\"read\", Wrapper { level: Level::Read })]",
    ];
    for (n, table) in counted.iter().enumerate() {
        let code = format!("fn f(a: &Args) {{ let _ = {table}; }}");
        let expected = if n == 0 { 2 } else { 1 };
        assert_eq!(found_in(&code, &words).word_literals, expected, "{table}");
    }
    let not_counted = [
        "[(\"read\", a.limit.map(|n| n.to_string()))]",
        "[(\"read\", &a.value)]",
        "[(\"read\", a.limit)]",
        "[(\"read\", value.clone())]",
        "[(\"read\", limit)]",
        "[(\"read\", a.error.as_deref())]",
    ];
    for table in not_counted {
        let code = format!("fn f(a: &Args, value: String, limit: u8) {{ let _ = {table}; }}");
        assert_eq!(found_in(&code, &words).word_literals, 0, "{table}");
    }
    // `cfg(any(test, ..))` is code outside the tests; `cfg(test)` and `all(test, ..)` are not.
    let any = "#[cfg(any(test, feature = \"x\"))] fn f(x: &str) -> bool { x == \"read\" }";
    assert_eq!(found_in(any, &words).word_literals, 1);
    let all = "#[cfg(all(test, unix))] fn f(x: &str) -> bool { x == \"read\" }";
    assert_eq!(found_in(all, &words).word_literals, 0);
    // Text types: `Option<&str>`, `Cow<str>`, `impl AsRef<str>`; and the new kinds.
    for ty in [
        "Option<&str>",
        "Cow<'_, str>",
        "impl AsRef<str>",
        "Arc<str>",
    ] {
        let code = format!("fn f(application: {ty}) {{}}");
        assert_eq!(found_in(&code, &[]).named_text, 1, "{ty}");
    }
    for name in ["access", "kind", "level"] {
        let code = format!("fn f({name}: &str) {{}}");
        assert_eq!(found_in(&code, &[]).named_text, 1, "{name}");
    }
    // A field of text type named like a name.
    let field =
        "struct S { application: String, user_id: Option<String>, n: String, group: Group }";
    assert_eq!(found_in(field, &[]).named_fields, 2);
    let test_field = "#[cfg(test)] struct S { application: String }";
    assert_eq!(found_in(test_field, &[]).named_fields, 0);
}

#[test]
fn an_old_validator_and_an_open_name_are_found() {
    let call = "fn f(n: &str) -> bool { check_name(n).is_ok() && crate::resources::is_group(n) }";
    assert_eq!(found_in(call, &[]).old_validators, 2);
    let open = "pub struct ApplicationName(pub String);";
    assert_eq!(found_in(open, &[]).open_names, ["ApplicationName"]);
    let closed = "pub struct Group(String);";
    assert!(found_in(closed, &[]).open_names.is_empty());
}

#[test]
fn a_words_set_is_read_from_the_macro() {
    let code = "words! { /// doc\n Reason { /// a\n A => \"a-b\", B => \"c\", } }";
    let found = found_in(code, &[]);
    assert_eq!(
        found.sets,
        [("Reason".to_owned(), vec!["a-b".to_owned(), "c".to_owned()])]
    );
}
