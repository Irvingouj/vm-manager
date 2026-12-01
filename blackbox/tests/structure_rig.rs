//! The black-box rig waits one way (AGENTS.md, rule 7, for the rig): this
//! reads the rig's Rust (`blackbox/src/**` and `blackbox/tests/*.rs`) as a
//! tree (`syn`) and fails on
//!
//! - a `loop`, `while` or `for` whose body sleeps: `std::thread::sleep(..)`,
//!   `thread::sleep(..)`, `tokio::time::sleep(..)` or `sleep_until(..)` by
//!   any path through `thread` or `time` (or an alias of `std::thread` or
//!   `tokio::time`), and their `sleep` imported bare or renamed (`use ..
//!   sleep as nap`), awaited or not. A `sleep` of another module (the step
//!   builder `blackbox::transactions::sleep`) is not a pause. That is a wait written as look, pause, look again; the
//!   rig's one home for it is `blackbox/src/wait.rs` (`wait::until`,
//!   `wait::poll_until` and the rest). A sleep in a closure inside a loop
//!   counts; a sleep in a function item defined inside a loop does not (it is
//!   a function of its own), nor a sleep inside a macro's tokens.
//!
//! - an `#[allow(..)]` or `#![allow(..)]` anywhere in the rig (AGENTS.md,
//!   rule 10): what every file of the rig may do that the program may not
//!   (`unwrap`, `expect`, `panic!`, indexing: a failed expectation is a
//!   failing test) is allowed once, in `blackbox/Cargo.toml`'s `[lints]`, and
//!   a lint one file needs besides is an `#![expect(.., reason = "..")]`,
//!   which fails when it is no longer needed;
//! - a `[lints]` table of `blackbox/Cargo.toml` that is not the workspace's
//!   (`[workspace.lints]` of the root `Cargo.toml`) with exactly the lints of
//!   [`RIG_ALLOWS`] set to `allow`: Cargo does not let a member add to the
//!   workspace's table, so the rig holds a copy, and this keeps it the same;
//! - a person defined by hand outside `blackbox/src/people.rs`: a function
//!   (free or in an `impl`) whose body is only `User::new(..)` of a string
//!   literal, a reference or a constant, or a call of a person of `people`,
//!   with or without `.in_groups(..)`. The people the tests act as have one
//!   home, and what differs (the Groups) is said at the call
//!   (`people::alice().in_groups(&["staff"])`); a helper that makes a User
//!   from a parameter (`crew(id)`, `user(n)`) is not a person and is allowed;
//! - a person written inline outside `blackbox/src/people.rs`:
//!   `User::new(..)` anywhere (a test, a helper, a list, a macro's
//!   arguments) of a string literal that has a person's form (lower-case
//!   ASCII letters and digits in words joined by hyphens: `"carol"`,
//!   `"it-admin-2"`), or of a constant naming a person's id (`INSTALLER`,
//!   `out_of_reach::WRITER`, or one of the file whose literal has that
//!   form). A User made from a variable, a field or a computed text, and a
//!   literal that is not of a person's form (capitals, spaces, markup,
//!   letters outside ASCII: the text a test tries on the program) are not
//!   people and are allowed;
//! - a helper written twice: a top-level function of `blackbox/tests/*.rs`
//!   that is not a test, whose body (read as tokens: whitespace and comments
//!   ignored, the name and the parameters not compared) is [`HELPER_TOKENS`]
//!   tokens or more and is the body of a top-level function of another test
//!   file too. A helper the files share has one home in `blackbox/src/` (for
//!   the structure tests, `blackbox/tests/support/`).
//!
//! Unlike the program's structure tests, nothing is skipped by `#[test]` or
//! `cfg(test)`: the rig is test code throughout.
//!
//! The exceptions that remain are named below with their number and a
//! reason, and the number must be exact: one that is removed makes the test
//! fail until the number is lowered, so the list only shrinks.
//!
//! Files only: nothing is built.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, ItemFn, UseTree};

mod support;
use support::{hold, root, rust_files};

/// The rig's one home of a wait.
const HOME: &str = "blackbox/src/wait.rs";

/// Where a loop's body sleeps outside [`HOME`], with the number and why it
/// is not a wait. Four kinds are left: a stand-in server's accept loop (a
/// pause after a non-blocking accept found nobody, until it is told to
/// stop), a retry bounded by a number of tries, the `retry-after` an answer
/// names, and pacing (an action done a pause apart: writes, sends, batches
/// of connections, a rest before a reading).
const SLEEP_LOOPS_ALLOWED: [(&str, usize); 22] = [
    // `get_honouring_retry_after`: the pause is the `retry-after` each `503` names.
    ("blackbox/src/engine_process.rs", 1),
    // The stand-in server's accept loop.
    ("blackbox/src/http.rs", 1),
    // A program's start tried again five times, 2 s times the try apart: a retry bounded by tries.
    ("blackbox/src/natives.rs", 1),
    // The identity provider's accept loop (on `WouldBlock` and on another error).
    ("blackbox/src/oidc.rs", 2),
    // The origin's accept loop (on `WouldBlock` and on another error).
    ("blackbox/src/outbound.rs", 2),
    // The proxy's accept loop, and its relay that holds the bytes it caught until the test lets them go or fails them, while it also pumps the connection.
    ("blackbox/src/outbound_surface.rs", 2),
    // A download tried again `DOWNLOAD_TRIES` times, each pause from its table: a retry bounded by tries.
    ("blackbox/src/postgres.rs", 1),
    // A privilege statement tried again on `tuple concurrently updated`, `PRIVILEGE_TRIES` times: a retry bounded by tries.
    ("blackbox/src/sql.rs", 1),
    // The pretender's accept loop.
    ("blackbox/src/tool.rs", 1),
    // Pacing: a 2 s rest after each 200 requests of a route, before the memory is read.
    ("blackbox/tests/body_ends.rs", 2),
    // Pacing: at most four chunks written 4 s apart; the write that fails is what the test looks for.
    ("blackbox/tests/body_request.rs", 1),
    // The stand-in server's accept loop.
    ("blackbox/tests/browser_harness.rs", 1),
    // Pacing: 50 ms after writing a case's schema, before its tree snapshot, so that what the run writes has a later time.
    ("blackbox/tests/generate_needs.rs", 2),
    // The stand-in download server's accept loop.
    ("blackbox/tests/harness_downloads.rs", 1),
    // Pacing: the small writes spread over `SMALL_WRITES_OVER`.
    ("blackbox/tests/history_shipping.rs", 1),
    // Pacing: 1 s for each signal's run to be in its request before the signal; nothing outside says it is.
    ("blackbox/tests/local_processes.rs", 1),
    // Pacing: `PAUSE` between batches of `BATCH` connections held in their handshake.
    ("blackbox/tests/own_tls_handshake_bound.rs", 1),
    // The `retry-after` each `503` names, waited out (a red test of a future design: changed mechanically only).
    ("blackbox/tests/process_local.rs", 1),
    // Pacing: 50 ms after writing a case's `tsconfig.json`, before its tree snapshot.
    ("blackbox/tests/project_check_needs.rs", 1),
    // Pacing: `PAUSE` between batches of `BATCH` connections held open.
    ("blackbox/tests/serve_open_files.rs", 1),
    // Pacing: Versions sent 100 ms apart under traffic.
    ("blackbox/tests/serving_versions.rs", 1),
    // Pacing per target: 1.5 s for a timer the leftover code armed to fire, if it ever runs; what it did is read after.
    ("blackbox/tests/tx_raw_ownership.rs", 1),
];

/// The modules that pause: `std::thread` and `tokio::time` (by the name
/// their last segment has, `thread` or `time`).
const PAUSING_MODULES: [&str; 2] = ["thread", "time"];

/// What a file imports that pauses: the names `sleep` or `sleep_until` of
/// `std::thread` or `tokio::time` are imported under (`use
/// std::thread::sleep;`, `use tokio::time::sleep as nap;`), and the names
/// those modules are imported under (`use std::thread;`, `use std::thread
/// as t;`). A `sleep` of another module (a step builder named `sleep`) is
/// not a pause.
#[derive(Default)]
struct Imports {
    sleeps: BTreeSet<String>,
    modules: BTreeSet<String>,
}

impl Imports {
    fn read(&mut self, tree: &UseTree, prefix: &mut Vec<String>) {
        match tree {
            UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.read(&p.tree, prefix);
                prefix.pop();
            }
            UseTree::Name(n) => {
                let name = n.ident.to_string();
                self.note(prefix, &name, &name);
            }
            UseTree::Rename(r) => {
                self.note(prefix, &r.ident.to_string(), &r.rename.to_string());
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    self.read(item, prefix);
                }
            }
            UseTree::Glob(_) => {}
        }
    }

    /// `prefix::name` imported as `alias`.
    fn note(&mut self, prefix: &[String], name: &str, alias: &str) {
        let parent = prefix.last().map(String::as_str);
        if (name == "sleep" || name == "sleep_until")
            && parent.is_some_and(|p| PAUSING_MODULES.contains(&p))
        {
            self.sleeps.insert(alias.to_owned());
        }
        // `std::thread`, `tokio::time`, or `std::thread::{self, ..}`.
        let (module, root) = if name == "self" {
            (parent, prefix.first().map(String::as_str))
        } else {
            (Some(name), prefix.first().map(String::as_str))
        };
        if module.is_some_and(|m| PAUSING_MODULES.contains(&m))
            && root.is_some_and(|r| r == "std" || r == "tokio")
        {
            let shown = if name == "self" { parent } else { Some(alias) };
            if let Some(shown) = shown {
                self.modules.insert(shown.to_owned());
            }
        }
    }
}

impl<'ast> Visit<'ast> for Imports {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.read(&item.tree, &mut Vec::new());
    }
}

/// Counts the sleeps inside a loop's body.
struct Sleeps<'a> {
    imported: &'a Imports,
    loops: usize,
    found: usize,
}

impl Sleeps<'_> {
    fn is_sleep(&self, call: &ExprCall) -> bool {
        let Expr::Path(p) = &*call.func else {
            return false;
        };
        let segments: Vec<String> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        match segments.as_slice() {
            [name] => self.imported.sleeps.contains(name),
            [.., module, last] => {
                (last == "sleep" || last == "sleep_until")
                    && (PAUSING_MODULES.contains(&module.as_str())
                        || self.imported.modules.contains(module))
            }
            [] => false,
        }
    }
}

impl<'ast> Visit<'ast> for Sleeps<'_> {
    fn visit_expr_loop(&mut self, l: &'ast syn::ExprLoop) {
        self.loops += 1;
        visit::visit_expr_loop(self, l);
        self.loops -= 1;
    }
    fn visit_expr_while(&mut self, l: &'ast syn::ExprWhile) {
        self.loops += 1;
        visit::visit_expr_while(self, l);
        self.loops -= 1;
    }
    fn visit_expr_for_loop(&mut self, l: &'ast syn::ExprForLoop) {
        self.loops += 1;
        visit::visit_expr_for_loop(self, l);
        self.loops -= 1;
    }
    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if self.loops > 0 && self.is_sleep(call) {
            self.found += 1;
        }
        visit::visit_expr_call(self, call);
    }
    fn visit_item_fn(&mut self, f: &'ast ItemFn) {
        let loops = std::mem::take(&mut self.loops);
        visit::visit_item_fn(self, f);
        self.loops = loops;
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let loops = std::mem::take(&mut self.loops);
        visit::visit_impl_item_fn(self, f);
        self.loops = loops;
    }
}

/// How many sleeps `source` has inside a loop's body.
fn sleep_loops(source: &str) -> usize {
    let file = syn::parse_file(source).expect("a file of the rig parses");
    let mut imports = Imports::default();
    imports.visit_file(&file);
    let mut sleeps = Sleeps {
        imported: &imports,
        loops: 0,
        found: 0,
    };
    sleeps.visit_file(&file);
    sleeps.found
}

/// Every `.rs` file of the rig, from the repository's root, with its text:
/// `blackbox/src/**` and `blackbox/tests/*.rs` (the support files of the
/// structure tests under `tests/support/` too).
fn rig_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&root().join("blackbox/src"), &mut files);
    rust_files(&root().join("blackbox/tests"), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let shown = shown(&file);
            let text = fs::read_to_string(&file).unwrap();
            (shown, text)
        })
        .collect()
}

fn shown(file: &Path) -> String {
    file.strip_prefix(root())
        .unwrap()
        .to_str()
        .unwrap()
        .replace('\\', "/")
}

#[test]
fn a_wait_in_the_rig_is_the_wait_module_s() {
    let mut found = BTreeMap::new();
    for (file, text) in rig_files() {
        if file == HOME {
            continue;
        }
        let n = sleep_loops(&text);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "a sleep in a loop's body",
        "Wait with `blackbox::wait` (`until`, `within`, `probe`, `poll_until`, `eventually_every`, \
         `forever`; `rounds` for what must hold for a while): \
         it keeps the limit, the pause and the words of the failure in one place (AGENTS.md, \
         rule 7). A loop that sleeps and is no wait is listed here with its reason",
        &found,
        &SLEEP_LOOPS_ALLOWED,
    );
}

#[test]
fn the_check_for_sleeps_in_loops_reads_what_it_should() {
    for (code, n) in [
        // Each spelling of a thread's sleep in each kind of loop.
        ("fn f() { loop { std::thread::sleep(d); } }", 1),
        (
            "use std::thread;\nfn f() { while x() { thread::sleep(d); } }",
            1,
        ),
        (
            "use std::thread::sleep;\nfn f() { for _ in 0..3 { sleep(d); } }",
            1,
        ),
        (
            "use std::thread::sleep as nap;\nfn f() { loop { nap(d); } }",
            1,
        ),
        (
            "use std::{thread::{self, sleep}};\nfn f() { loop { sleep(d); } }",
            1,
        ),
        // Tokio's, awaited, by its path, imported, or held first.
        ("async fn f() { loop { tokio::time::sleep(d).await; } }", 1),
        (
            "use tokio::time::sleep;\nasync fn f() { while x() { sleep(d).await; } }",
            1,
        ),
        ("async fn f() { loop { time::sleep_until(t).await; } }", 1),
        (
            "async fn f() { loop { let s = tokio::time::sleep(d); s.await; } }",
            1,
        ),
        // In a closure inside a loop, in a test, in a method, nested loops.
        (
            "fn f() { loop { let g = || std::thread::sleep(d); g(); } }",
            1,
        ),
        ("#[test]\nfn f() { loop { std::thread::sleep(d); } }", 1),
        (
            "#[cfg(test)]\nmod t { fn f() { loop { std::thread::sleep(d); } } }",
            1,
        ),
        (
            "impl S { fn f(&self) { loop { std::thread::sleep(d); } } }",
            1,
        ),
        (
            "fn f() { loop { while y() { std::thread::sleep(d); } } }",
            1,
        ),
        // Not in a loop, a function item of its own, a method named sleep,
        // a local `sleep` that was not imported, inside a macro's tokens.
        ("fn f() { std::thread::sleep(d); }", 0),
        (
            "fn f() { loop { fn g() { std::thread::sleep(d); } break; } }",
            0,
        ),
        ("fn f() { loop { clock.sleep(d); } }", 0),
        ("fn f() { loop { sleep(d); } }", 0),
        (
            "async fn f() { loop { tokio::select! { () = tokio::time::sleep(d) => {} } } }",
            0,
        ),
        ("fn f() { std::thread::sleep(d); loop { break; } }", 0),
        // A module of the pausing ones imported under another name.
        ("use std::thread as t;\nfn f() { loop { t::sleep(d); } }", 1),
        (
            "use tokio::time::{self};\nasync fn f() { loop { time::sleep(d).await; } }",
            1,
        ),
        // A `sleep` of another module: a step that a fixture is told to
        // run, not a pause of the rig.
        (
            "use blackbox::transactions::{sleep, step};\nfn f() { for _ in 0..3 { steps.push(sleep(150)); } }",
            0,
        ),
        (
            "fn f() { loop { steps.push(transactions::sleep(150)); } }",
            0,
        ),
        (
            "use blackbox::transactions as t;\nfn f() { loop { t::sleep(1); } }",
            0,
        ),
    ] {
        assert_eq!(sleep_loops(code), n, "{code}");
    }
}

/// The lints the rig allows in every file, where the workspace denies them:
/// test code, where a failed expectation is a failing test.
const RIG_ALLOWS: [&str; 4] = ["unwrap_used", "expect_used", "panic", "indexing_slicing"];

/// Where an `allow` attribute is still written, with the number and why.
const ALLOWS_ALLOWED: [(&str, usize); 0] = [];

/// How many `#[allow(..)]` and `#![allow(..)]` attributes `source` holds.
fn allows(source: &str) -> usize {
    struct Allows(usize);
    impl<'ast> Visit<'ast> for Allows {
        fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
            if attr.path().is_ident("allow") {
                self.0 += 1;
            }
            visit::visit_attribute(self, attr);
        }
    }
    let file = syn::parse_file(source).expect("a file of the rig parses");
    let mut found = Allows(0);
    found.visit_file(&file);
    found.0
}

#[test]
fn the_rig_says_why_with_expect_and_allows_its_four_lints_once() {
    let mut found = BTreeMap::new();
    for (file, text) in rig_files() {
        let n = allows(&text);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "an `allow` attribute",
        "The rig's four lints are allowed once in `blackbox/Cargo.toml`; a lint one file needs \
         besides is `#![expect(.., reason = \"..\")]` (AGENTS.md, rule 10)",
        &found,
        &ALLOWS_ALLOWED,
    );
}

#[test]
fn the_check_for_allows_reads_what_it_should() {
    for (code, n) in [
        ("#![allow(clippy::panic, reason = \"r\")]\nfn f() {}", 1),
        ("#[allow(dead_code)]\nfn f() {}", 1),
        ("fn f() { #[allow(unused)] let x = 1; }", 1),
        ("#![expect(clippy::panic, reason = \"r\")]\nfn f() {}", 0),
        ("fn f() { o.allow(&host); }", 0),
    ] {
        assert_eq!(allows(code), n, "{code}");
    }
}

/// The rig's one home of the people the tests act as.
const PEOPLE: &str = "blackbox/src/people.rs";

/// Where a person is still defined by hand outside [`PEOPLE`], with the
/// number and why.
const PEOPLE_ALLOWED: [(&str, usize); 0] = [];

/// How many functions of `source` are a person written by hand: a body that
/// is only `User::new(..)` of a string literal or a constant (a name in
/// capitals), or a person of [`PEOPLE`] (`people::alice()`, or `alice()`
/// imported from it), with `.in_groups(..)` or not. Such a function hides
/// what a request is made as behind a name that means other Groups in each
/// file. A function that makes a User from its parameter or a generated
/// name is not a person written by hand.
fn hand_people(source: &str) -> usize {
    /// The names a file imports from `people`.
    fn imported(tree: &UseTree, under_people: bool, names: &mut BTreeSet<String>) {
        match tree {
            UseTree::Path(p) => imported(&p.tree, under_people || p.ident == "people", names),
            UseTree::Name(n) if under_people => {
                names.insert(n.ident.to_string());
            }
            UseTree::Rename(r) if under_people => {
                names.insert(r.rename.to_string());
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    imported(item, under_people, names);
                }
            }
            UseTree::Name(_) | UseTree::Rename(_) | UseTree::Glob(_) => {}
        }
    }

    /// A name in capitals: a constant.
    fn is_constant(path: &syn::Path) -> bool {
        path.segments.last().is_some_and(|s| {
            let name = s.ident.to_string();
            name.chars().any(|c| c.is_ascii_uppercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
    }

    /// `"alice"`, `&"alice"`, `INSTALLER`, `crate::vm::INSTALLER`.
    fn is_fixed_name(arg: &Expr) -> bool {
        match arg {
            Expr::Lit(l) => matches!(l.lit, syn::Lit::Str(_)),
            Expr::Reference(r) => is_fixed_name(&r.expr),
            Expr::Paren(p) => is_fixed_name(&p.expr),
            Expr::Path(p) => is_constant(&p.path),
            _ => false,
        }
    }

    fn is_person(expr: &Expr, people: &BTreeSet<String>) -> bool {
        match expr {
            Expr::Paren(p) => is_person(&p.expr, people),
            Expr::Group(g) => is_person(&g.expr, people),
            Expr::MethodCall(m) if m.method == "in_groups" => is_person(&m.receiver, people),
            Expr::Call(call) => {
                let Expr::Path(p) = &*call.func else {
                    return false;
                };
                let segments: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                match segments.as_slice() {
                    [.., user, new] if user == "User" && new == "new" => {
                        call.args.len() == 1 && call.args.iter().all(is_fixed_name)
                    }
                    [.., module, _] if module == "people" => call.args.is_empty(),
                    [name] => call.args.is_empty() && people.contains(name),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_hand_person(block: &syn::Block, people: &BTreeSet<String>) -> bool {
        match block.stmts.as_slice() {
            [syn::Stmt::Expr(expr, None)] => is_person(expr, people),
            _ => false,
        }
    }

    struct People<'a> {
        imported: &'a BTreeSet<String>,
        found: usize,
    }
    impl<'ast> Visit<'ast> for People<'_> {
        fn visit_item_fn(&mut self, f: &'ast ItemFn) {
            if is_hand_person(&f.block, self.imported) {
                self.found += 1;
            }
            visit::visit_item_fn(self, f);
        }
        fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
            if is_hand_person(&f.block, self.imported) {
                self.found += 1;
            }
            visit::visit_impl_item_fn(self, f);
        }
    }

    struct Imports(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Imports {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            imported(&item.tree, false, &mut self.0);
        }
    }

    let file = syn::parse_file(source).expect("a file of the rig parses");
    let mut imports = Imports(BTreeSet::new());
    imports.visit_file(&file);
    let mut people = People {
        imported: &imports.0,
        found: 0,
    };
    people.visit_file(&file);
    people.found
}

#[test]
fn the_people_the_tests_act_as_are_the_people_module_s() {
    let mut found = BTreeMap::new();
    for (file, text) in rig_files() {
        if file == PEOPLE {
            continue;
        }
        let n = hand_people(&text);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "a person defined by hand (a function that is only `User::new(..)` of a fixed name, \
         or a person of `people`, with `.in_groups(..)` or not)",
        "Take the person from `blackbox::people` (`alice()`, `installer()`, \
         `administrator()`) and say the Groups a request needs at the request: \
         `alice().in_groups(&[\"staff\"])`. A name the tests share is added to `people.rs`; \
         a function that defines a person by hand is listed here with its reason",
        &found,
        &PEOPLE_ALLOWED,
    );
}

#[test]
fn the_check_for_people_defined_by_hand_reads_what_it_should() {
    for (code, n) in [
        // A person by a literal or a constant, with Groups or not, by any
        // path of `User`, in a function or a method.
        ("fn alice() -> User { User::new(\"alice\") }", 1),
        (
            "fn alice() -> User { User::new(\"alice\").in_groups(&[\"staff\"]) }",
            1,
        ),
        (
            "fn rita() -> User { User::new(\"rita\").in_groups(&[READERS]) }",
            1,
        ),
        ("fn alice() -> User { User::new(INSTALLER) }", 1),
        ("fn alice() -> User { User::new(crate::vm::INSTALLER) }", 1),
        (
            "pub fn dana() -> crate::http::User { crate::http::User::new(\"dana\").in_groups(&[BUILDERS]) }",
            1,
        ),
        (
            "impl H { pub fn user() -> User { User::new(\"alice\") } }",
            1,
        ),
        (
            "#[test]\nfn t() { fn bob() -> User { User::new(\"bob\") } }",
            1,
        ),
        // A person of `people` given Groups again, or only renamed.
        (
            "fn alice() -> User { people::alice().in_groups(&[\"staff\"]) }",
            1,
        ),
        (
            "use blackbox::people::alice;\nfn staff() -> User { alice().in_groups(&[\"staff\"]) }",
            1,
        ),
        (
            "use blackbox::people::{bob as b};\nfn bob() -> User { b() }",
            1,
        ),
        (
            "fn administrator() -> User { crate::people::administrator() }",
            1,
        ),
        // A User made from a parameter or a generated name, a function that
        // does more, a call of another module's function, a person made at
        // the call.
        (
            "fn crew(id: &str) -> User { User::new(id).in_groups(&[CREW]) }",
            0,
        ),
        (
            "fn user(n: usize) -> User { User::new(&format!(\"user-{n}\")) }",
            0,
        ),
        (
            "fn user_for(actor: &str) -> User { if actor == \"user\" { alice() } else { bob() } }",
            0,
        ),
        ("fn f() -> User { let u = User::new(\"alice\"); u }", 0),
        ("fn f() -> User { other::alice() }", 0),
        ("fn f() -> User { alice() }", 0),
        (
            "fn t() { vm.api_as(&User::new(\"alice\").in_groups(&[\"staff\"])); }",
            0,
        ),
    ] {
        assert_eq!(hand_people(code), n, "{code}");
    }
}

/// Where a person is still written inline outside [`PEOPLE`], with the
/// number and why: a name of a person's form that is the text under test,
/// not a person the test acts as.
const INLINE_PEOPLE_ALLOWED: [(&str, usize); 1] = [
    // `alice2`, `xalice`, `alic`, `bob2` and `finance`: names next to a Contributor's
    // (`alice`, `bob`) or a Group's (`finance`), each tried to show that a
    // name is compared exactly; the text is what the test is about.
    ("blackbox/tests/sharing_opening.rs", 5),
];

/// Whether `name` has the form of a person's id in [`PEOPLE`]: lower-case
/// ASCII letters and digits, in words joined by single hyphens, beginning
/// with a letter (`alice`, `it-admin-2`, `fixture-installer`). Anything
/// else (a capital, a space, a `+`, `<`, `,` or `'`, a letter outside
/// ASCII, a character no one sees, nothing at all) is a text a test tries
/// on the program, not a person it acts as.
fn has_person_form(name: &str) -> bool {
    name.split('-').all(|word| {
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    }) && name.starts_with(|c: char| c.is_ascii_lowercase())
}

/// How many Users of `source` are a person written inline: `User::new(..)`
/// (by any path, or by a name `User` is imported under) of
///
/// - a string literal of [`has_person_form`] (`User::new("carol")`,
///   `&"carol"`), or
/// - a constant (a name in capitals) the file does not define, which is a
///   person's id of another module (`INSTALLER`, `out_of_reach::WRITER`), or
///   one the file defines as a literal of [`has_person_form`]
///
/// anywhere: in a test, a helper, a list of people, a macro's arguments.
/// What is not counted: a User made from a variable, a parameter, a field
/// (`&administrator().id`), a `format!` or another computed text (a loop's
/// number, a generated name), and a literal or a constant of the file whose
/// text is not of a person's form (a name with capitals, spaces, markup or
/// letters outside ASCII: the text under test).
fn inline_people(source: &str) -> usize {
    /// The names `User` is imported under, besides `User`.
    fn user_aliases(tree: &UseTree, names: &mut BTreeSet<String>) {
        match tree {
            UseTree::Path(p) => user_aliases(&p.tree, names),
            UseTree::Rename(r) if r.ident == "User" => {
                names.insert(r.rename.to_string());
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    user_aliases(item, names);
                }
            }
            UseTree::Name(_) | UseTree::Rename(_) | UseTree::Glob(_) => {}
        }
    }

    /// The file's constants that are a string literal, with their text.
    struct Constants(BTreeMap<String, String>);
    impl<'ast> Visit<'ast> for Constants {
        fn visit_item_const(&mut self, c: &'ast syn::ItemConst) {
            if let Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = &*c.expr
            {
                self.0.insert(c.ident.to_string(), s.value());
            }
            visit::visit_item_const(self, c);
        }
    }

    struct Inline<'a> {
        users: &'a BTreeSet<String>,
        constants: &'a BTreeMap<String, String>,
        found: usize,
    }

    impl Inline<'_> {
        fn is_user_new(&self, func: &Expr) -> bool {
            let Expr::Path(p) = func else {
                return false;
            };
            let segments: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            match segments.as_slice() {
                [.., user, new] => new == "new" && self.users.contains(user),
                _ => false,
            }
        }

        fn is_fixed_person(&self, arg: &Expr) -> bool {
            match arg {
                Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(s),
                    ..
                }) => has_person_form(&s.value()),
                Expr::Reference(r) => self.is_fixed_person(&r.expr),
                Expr::Paren(p) => self.is_fixed_person(&p.expr),
                Expr::Group(g) => self.is_fixed_person(&g.expr),
                Expr::Path(p) => {
                    let Some(last) = p.path.segments.last() else {
                        return false;
                    };
                    let name = last.ident.to_string();
                    let is_constant = name.chars().any(|c| c.is_ascii_uppercase())
                        && name
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                    if !is_constant {
                        return false;
                    }
                    match (p.path.segments.len(), self.constants.get(&name)) {
                        (1, Some(text)) => has_person_form(text),
                        _ => true,
                    }
                }
                _ => false,
            }
        }
    }

    impl<'ast> Visit<'ast> for Inline<'_> {
        fn visit_expr_call(&mut self, call: &'ast ExprCall) {
            if self.is_user_new(&call.func)
                && call.args.len() == 1
                && call.args.iter().all(|a| self.is_fixed_person(a))
            {
                self.found += 1;
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            // A macro's arguments, where they read as expressions
            // (`assert_eq!(.., User::new("zed"))`, `vec![..]`).
            if let Ok(args) = mac.parse_body_with(
                syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated,
            ) {
                for arg in &args {
                    self.visit_expr(arg);
                }
            }
            visit::visit_macro(self, mac);
        }
    }

    struct Imports(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Imports {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            user_aliases(&item.tree, &mut self.0);
        }
    }

    let file = syn::parse_file(source).expect("a file of the rig parses");
    let mut users = Imports(BTreeSet::from(["User".to_owned()]));
    users.visit_file(&file);
    let mut constants = Constants(BTreeMap::new());
    constants.visit_file(&file);
    let mut inline = Inline {
        users: &users.0,
        constants: &constants.0,
        found: 0,
    };
    inline.visit_file(&file);
    inline.found
}

#[test]
fn the_people_the_tests_act_as_are_not_written_inline() {
    let mut found = BTreeMap::new();
    for (file, text) in rig_files() {
        if file == PEOPLE {
            continue;
        }
        let n = inline_people(&text);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "a person written inline (`User::new(..)` of a literal of a person's form, or of a \
         constant naming a person)",
        "Take the person from `blackbox::people` (`carol()`, `installer()`, \
         `administrator()`) and say the Groups at the request: \
         `carol().in_groups(&[\"finance\"])`. A name that is new is added to `people.rs`; a \
         text the test tries on the program (capitals, spaces, markup, letters outside ASCII) \
         is not of a person's form and is not counted; a name of a person's form that is the \
         text under test is listed here with its reason",
        &found,
        &INLINE_PEOPLE_ALLOWED,
    );
}

#[test]
fn the_check_for_people_written_inline_reads_what_it_should() {
    for (code, n) in [
        // A literal of a person's form, with Groups or not, by any path of
        // `User` or an alias, borrowed, in a list, in a macro's arguments.
        ("fn t() { vm.api_as(&User::new(\"carol\")); }", 1),
        (
            "fn t() { vm.api_as(&User::new(\"bob\").in_groups(&[\"staff\"])); }",
            1,
        ),
        ("fn t() { let u = blackbox::User::new(\"it-admin-2\"); }", 1),
        ("fn t() { let u = crate::http::User::new(&\"u2\"); }", 1),
        (
            "use blackbox::http::User as Person;\nfn t() { let u = Person::new(\"zed\"); }",
            1,
        ),
        (
            "fn t() { for u in [bob(), User::new(\"nora\"), User::new(\"x\")] {} }",
            2,
        ),
        (
            "fn t() { assert_eq!(listed(&vm, &User::new(\"zed\")), pairs(&[])); }",
            1,
        ),
        ("fn t() { let all = vec![User::new(\"ann\")]; }", 1),
        // A constant of another module, by any path, or one of the file
        // whose text is a person's.
        ("fn t() { vm.api_as(&User::new(INSTALLER)); }", 1),
        (
            "fn t() { vm.api_as(&User::new(blackbox::out_of_reach::WRITER)); }",
            1,
        ),
        (
            "const WHO: &str = \"rena\";\nfn t() { vm.api_as(&User::new(WHO)); }",
            1,
        ),
        // A person defined by hand is also a person written inline.
        ("fn alice() -> User { User::new(\"alice\") }", 1),
        // A text under test: not of a person's form.
        ("fn t() { let u = User::new(\"ALICE\"); }", 0),
        ("fn t() { let u = User::new(\"Bob\"); }", 0),
        ("fn t() { let u = User::new(\"zoë-数据\"); }", 0),
        ("fn t() { let u = User::new(\"\\u{0430}lice\"); }", 0),
        ("fn t() { let u = User::new(\"alice\\u{200b}\"); }", 0),
        ("fn t() { let u = User::new(\"alice,bob\"); }", 0),
        ("fn t() { let u = User::new(\"ann ops\"); }", 0),
        ("fn t() { let u = User::new(\"ann+ops\"); }", 0),
        ("fn t() { let u = User::new(\"<b>bob</b>\"); }", 0),
        ("fn t() { let u = User::new(\"The DevOps team\"); }", 0),
        ("fn t() { let u = User::new(\"\"); }", 0),
        ("fn t() { let u = User::new(\"-bob\"); }", 0),
        ("fn t() { let u = User::new(\"bob-\"); }", 0),
        ("fn t() { let u = User::new(\"a--b\"); }", 0),
        ("fn t() { let u = User::new(\"2bob\"); }", 0),
        (
            "const HOSTILE: &str = \"<i>o'neil</i>\";\nfn t() { let u = User::new(HOSTILE); }",
            0,
        ),
        // Made from a variable, a parameter, a field, a computed text.
        ("fn crew(id: &str) -> User { User::new(id) }", 0),
        ("fn t() { let u = User::new(&administrator().id); }", 0),
        (
            "fn t(i: usize) { let u = User::new(&format!(\"reader-{i}\")); }",
            0,
        ),
        ("fn t() { let u = User::new(&\"u\".repeat(256)); }", 0),
        ("fn t() { let u = User::new(long.as_str()); }", 0),
        // Another type's `new`, a person of `people`.
        ("fn t() { let p = Person::new(\"ada-sub\"); }", 0),
        ("fn t() { let s = String::new(); }", 0),
        (
            "fn t() { vm.api_as(&carol().in_groups(&[\"finance\"])); }",
            0,
        ),
    ] {
        assert_eq!(inline_people(code), n, "{code}");
    }
}

#[test]
fn the_form_of_a_person_s_id_is_read_as_it_should() {
    for (name, person) in [
        ("alice", true),
        ("it-admin-2", true),
        ("fixture-installer", true),
        ("u4", true),
        ("x", true),
        ("Alice", false),
        ("ALICE", false),
        ("zoë", false),
        ("ann ops", false),
        ("ann+ops", false),
        ("alice,bob", false),
        ("", false),
        ("-a", false),
        ("a-", false),
        ("a--b", false),
        ("2a", false),
        ("a_b", false),
    ] {
        assert_eq!(has_person_form(name), person, "{name:?}");
    }
}

/// The `[lints]` of a manifest, read as TOML: `[workspace.lints]` of the
/// root's, `[lints]` of the rig's.
fn lints_of(path: &str, under: Under) -> toml::Table {
    let text = support::read(path);
    let all: toml::Table =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{path} does not read as TOML: {e}"));
    let table = match under {
        Under::Workspace => all.get("workspace").and_then(|w| w.get("lints")),
        Under::Package => all.get("lints"),
    };
    table
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_else(|| panic!("{path} has no lints table"))
}

/// Where a manifest keeps its lints.
#[derive(Clone, Copy)]
enum Under {
    Workspace,
    Package,
}

#[test]
fn the_rig_s_lints_are_the_workspace_s_with_its_four_allowed() {
    let workspace = lints_of("Cargo.toml", Under::Workspace);
    let rig = lints_of("blackbox/Cargo.toml", Under::Package);
    let mut expected = workspace;
    let clippy = expected
        .get_mut("clippy")
        .and_then(toml::Value::as_table_mut)
        .expect("the workspace has clippy lints");
    for lint in RIG_ALLOWS {
        assert!(
            clippy.contains_key(lint),
            "{lint} is in RIG_ALLOWS but the workspace does not set it: take it out of the list"
        );
        clippy.insert(lint.to_owned(), toml::Value::String("allow".to_owned()));
    }
    assert_eq!(
        rig, expected,
        "blackbox/Cargo.toml's [lints] must be the workspace's [workspace.lints] with only {RIG_ALLOWS:?} \
         set to \"allow\": copy what changed in the root Cargo.toml"
    );
}

/// The least size, in tokens (each identifier, literal and punctuation mark
/// counts one, `::` two, and a pair of brackets one), of a helper's body
/// that counts as written twice. Below it is a short call such as
/// `Site::start(&[ada()])` (9): a name of the file's own for something the
/// rig already has, which says what the file means by it. At it and above
/// (`Vm::start(&VmOptions::new().stand_in_sign_in())` is 14) the body is a
/// helper of its own. No body below it is in two files today.
const HELPER_TOKENS: usize = 12;

/// The files of `blackbox/tests/` that still hold a helper whose body is in
/// another file too, with the number of such helpers and why. A helper the
/// files share has one home in `blackbox/src/` (or, for the structure
/// tests, `blackbox/tests/support/`).
const HELPERS_TWICE_ALLOWED: [(&str, usize); 0] = [];

/// A top-level function of a test file that is not a test: its name and
/// its body as tokens.
struct Helper {
    name: String,
    body: String,
    tokens: usize,
}

/// How many tokens `stream` holds, a pair of brackets counting one.
fn tokens_in(stream: &proc_macro2::TokenStream) -> usize {
    stream
        .clone()
        .into_iter()
        .map(|tree| match tree {
            proc_macro2::TokenTree::Group(g) => 1 + tokens_in(&g.stream()),
            _ => 1,
        })
        .sum()
}

/// Whether the attribute `#[..]` (its bracket's tokens) marks a test:
/// `#[test]` by any path (`tokio::test`), or `#[cfg(test)]`.
fn marks_test(attribute: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<proc_macro2::TokenTree> = attribute.clone().into_iter().collect();
    let path: Vec<String> = trees
        .iter()
        .take_while(|t| !matches!(t, proc_macro2::TokenTree::Group(_)))
        .filter_map(|t| match t {
            proc_macro2::TokenTree::Ident(i) => Some(i.to_string()),
            _ => None,
        })
        .collect();
    match path.as_slice() {
        [.., last] if last == "test" => true,
        [only] if only == "cfg" => trees.iter().any(|t| match t {
            proc_macro2::TokenTree::Group(g) => g
                .stream()
                .into_iter()
                .any(|i| matches!(i, proc_macro2::TokenTree::Ident(i) if i == "test")),
            _ => false,
        }),
        _ => false,
    }
}

/// The top-level functions of `source` that are not tests, read as tokens:
/// comments and whitespace are gone, and a function inside a test, a module
/// or an `impl` is not top-level.
fn helpers_of(source: &str) -> Vec<Helper> {
    let stream: proc_macro2::TokenStream = source.parse().expect("a file of the rig tokenizes");
    let trees: Vec<proc_macro2::TokenTree> = stream.into_iter().collect();
    let mut found = Vec::new();
    let mut test = false;
    let mut name: Option<String> = None;
    let mut i = 0;
    while let Some(tree) = trees.get(i) {
        match tree {
            proc_macro2::TokenTree::Punct(p) if p.as_char() == '#' => {
                if let Some(proc_macro2::TokenTree::Group(g)) = trees.get(i + 1) {
                    test |= marks_test(&g.stream());
                    i += 1;
                }
            }
            proc_macro2::TokenTree::Ident(word) if word == "fn" => {
                if let Some(proc_macro2::TokenTree::Ident(called)) = trees.get(i + 1) {
                    name = Some(called.to_string());
                }
            }
            proc_macro2::TokenTree::Punct(p) if p.as_char() == ';' => {
                test = false;
                name = None;
            }
            proc_macro2::TokenTree::Group(g) if g.delimiter() == proc_macro2::Delimiter::Brace => {
                match name.take() {
                    Some(called) if !test => found.push(Helper {
                        name: called,
                        body: g.stream().to_string(),
                        tokens: tokens_in(&g.stream()),
                    }),
                    _ => {}
                }
                test = false;
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// For each file of `files` (name, text), how many of its helpers of
/// [`HELPER_TOKENS`] or more have a body that a helper of another file has
/// too, and which.
fn helpers_twice(files: &[(String, String)]) -> BTreeMap<String, Vec<String>> {
    let mut by_body: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (file, text) in files {
        for helper in helpers_of(text) {
            if helper.tokens >= HELPER_TOKENS {
                by_body
                    .entry(helper.body)
                    .or_default()
                    .insert((file.clone(), helper.name));
            }
        }
    }
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for holders in by_body.values() {
        let files: BTreeSet<&String> = holders.iter().map(|(f, _)| f).collect();
        if files.len() < 2 {
            continue;
        }
        for (file, name) in holders {
            let others: Vec<&str> = files
                .iter()
                .filter(|f| **f != file)
                .map(|f| f.as_str())
                .collect();
            found
                .entry(file.clone())
                .or_default()
                .push(format!("{name} (also in {})", others.join(", ")));
        }
    }
    found
}

/// The test files of the rig, `blackbox/tests/*.rs`, with their text.
fn test_files() -> Vec<(String, String)> {
    rig_files()
        .into_iter()
        .filter(|(file, _)| {
            file.strip_prefix("blackbox/tests/")
                .is_some_and(|rest| !rest.contains('/'))
        })
        .collect()
}

#[test]
fn a_helper_the_test_files_share_has_one_home() {
    let twice = helpers_twice(&test_files());
    let found: BTreeMap<String, usize> = twice.iter().map(|(f, h)| (f.clone(), h.len())).collect();
    let named: Vec<String> = twice
        .iter()
        .map(|(f, h)| format!("{f}: {}", h.join("; ")))
        .collect();
    hold(
        &format!(
            "a helper of {HELPER_TOKENS} tokens or more whose body another test file has too ({})",
            named.join(" | ")
        ),
        "Give the helper one home in `blackbox/src/` (the module of the thing it does, or a new \
         small module named for it) and import it where the copies were; a helper of the \
         structure tests goes to `blackbox/tests/support/`. Copies that differ only by a literal \
         or a name become one function with a parameter. A copy that must stay is listed here \
         with its reason",
        &found,
        &HELPERS_TWICE_ALLOWED,
    );
}

#[test]
fn the_check_for_helpers_written_twice_reads_what_it_should() {
    let files = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(f, t)| ((*f).to_owned(), (*t).to_owned()))
            .collect()
    };
    let counts = |pairs: &[(&str, &str)]| -> Vec<(String, usize)> {
        helpers_twice(&files(pairs))
            .into_iter()
            .map(|(f, h)| (f, h.len()))
            .collect()
    };
    let helper = "fn vm() -> Vm { Vm::start(&VmOptions::new().stand_in_sign_in()) }";
    // The same body in two files, whatever the name, the parameters, the
    // spacing, the comments and the visibility; counted in each file.
    assert_eq!(
        counts(&[("a.rs", helper), ("b.rs", helper)]),
        [("a.rs".to_owned(), 1), ("b.rs".to_owned(), 1)]
    );
    assert_eq!(
        counts(&[
            ("a.rs", helper),
            (
                "b.rs",
                "/// Doc.\npub(crate) fn start(_x: u8) -> Vm {\n    // A comment.\n    Vm::start(\n        &VmOptions::new()\n            .stand_in_sign_in(), /* more */\n    )\n}"
            ),
        ])
        .len(),
        0,
        "a trailing comma is another token: not the same body"
    );
    assert_eq!(
        counts(&[
            ("a.rs", helper),
            (
                "b.rs",
                "/// Doc.\npub(crate) fn start(_x: u8) -> Vm {\n    // A comment.\n    Vm::start(\n        &VmOptions::new()\n            .stand_in_sign_in() /* more */\n    )\n}"
            ),
        ]),
        [("a.rs".to_owned(), 1), ("b.rs".to_owned(), 1)]
    );
    // After attributes, a `const`, a `use`, a struct and an `impl`.
    assert_eq!(
        counts(&[
            ("a.rs", helper),
            (
                "b.rs",
                &format!(
                    "use x::y;\nconst N: usize = 3;\nstruct S {{ a: u8 }}\nimpl S {{ fn m() {{}} }}\n#[expect(dead_code, reason = \"r\")]\n{helper}"
                )
            ),
        ])
        .len(),
        2
    );
    // Twice in one file only, or once in each of two files but different.
    assert!(
        counts(&[(
            "a.rs",
            &format!("{helper}\n{}", helper.replace("vm()", "vm2()"))
        )])
        .is_empty()
    );
    assert!(
        counts(&[
            ("a.rs", helper),
            (
                "b.rs",
                &helper.replace("stand_in_sign_in", "administrators_group")
            ),
        ])
        .is_empty()
    );
    // A test, a test module's function, a method and a function inside a
    // test are not helpers of the file.
    for not_a_helper in [
        format!("#[test]\n{helper}"),
        format!("#[tokio::test]\nasync {helper}"),
        format!("#[test]\n#[ignore = \"needs Docker\"]\n{helper}"),
        format!("#[cfg(test)]\n{helper}"),
        format!("#[cfg(test)]\nmod tests {{ {helper} }}"),
        format!("impl S {{ {helper} }}"),
        format!("#[test]\nfn t() {{ {helper} }}"),
    ] {
        assert!(
            counts(&[("a.rs", helper), ("b.rs", &not_a_helper)]).is_empty(),
            "{not_a_helper}"
        );
    }
    // A body below the threshold is not counted; one at it is.
    let small = "fn site() -> Site { Site::start(&[ada()]) }";
    let mut sizes: Vec<usize> = helpers_of(small).iter().map(|h| h.tokens).collect();
    sizes.extend(helpers_of(helper).iter().map(|h| h.tokens));
    assert_eq!(sizes, [9, 14]);
    assert!(counts(&[("a.rs", small), ("b.rs", small)]).is_empty());
}
