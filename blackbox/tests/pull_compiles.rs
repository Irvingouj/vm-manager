//! The pulled definition compiles, typed queries type-check against it, and
//! a Version built from it reads the fixture database (CONTRACT.md,
//! "Pulling a Resource's structure: The definition", "The tool"; "The SDK:
//! A project"; ticket "Pull a Resource's structure as a typed Drizzle
//! definition": pulling a fixture database with the common column types,
//! keys, foreign keys and enums writes a definition that compiles, and
//! typed queries through `ctx.user().db(name)` type-check against it).
//!
//! The fixture project `fixtures/sdk/stockroom` holds a hand-written
//! definition of the part of the fixture database it uses (so that it
//! compiles in `npm test` before anything is pulled), application code
//! (`src/index.ts`) and type checks (`src/typed.ts`: selects with typed
//! columns, a join through a foreign key, inserts without the columns that
//! have a default, an enum's labels as a union, the unsupported columns
//! typed `unknown`). Each test copies it into a temporary project under the
//! repository's `target/`, removes the hand-written `resources/stock/`,
//! pulls with `vibe pull` into the copy, and runs `tsc` over the copy. The
//! statements the compiler must refuse ([`REFUSED`]: an insert without a
//! required column, a label that is not one) are written here, each into a
//! module of its own in the copy, and `tsc` must refuse each for its reason.

use std::fs;
use std::path::Path;

use blackbox::people::rita;
use blackbox::scenario::READERS;
use blackbox::sdk::{SDK_REQUEST_TIMEOUT, build, fixture_project, install};
use blackbox::structure::{STOCK, Stock, copy_project, type_check};
use blackbox::tool::Machine;
use serde_json::{Value, json};

const PROJECT: &str = "stockroom";

/// A statement the compiler must refuse against a definition of `stock`,
/// pulled or hand-written, and why: the diagnostic's code and a part of its
/// message that names the reason.
struct Refused {
    /// The module it is written into, under the project's `src/`.
    module: &'static str,
    statement: &'static str,
    code: &'static str,
    because: &'static str,
}

const REFUSED: [Refused; 3] = [
    // `label` is NOT NULL and has no default.
    Refused {
        module: "refused_label.ts",
        statement: r#"await db.insert(items).values({ siteId: 1, sku: "ZZ-9" });"#,
        code: "TS2769",
        because: "Property 'label' is missing",
    },
    // `amount` is NOT NULL and has no default.
    Refused {
        module: "refused_amount.ts",
        statement: "await db.insert(movements).values({ itemId: 1, seq: 2 });",
        code: "TS2769",
        because: "Property 'amount' is missing",
    },
    // "lost" is no label of `status`.
    Refused {
        module: "refused_status.ts",
        statement: r#"await db.insert(items).values({ siteId: 1, sku: "ZZ-9", label: "Washers", status: "lost" });"#,
        code: "TS2769",
        because: r#"Type '"lost"' is not assignable to type '"open" | "in progress" | "closed""#,
    },
];

/// An Application module of the stockroom project that runs `statement`
/// through `ctx.user().db("stock")`, as `src/typed.ts` runs its own.
fn module_with(statement: &str) -> String {
    format!(
        r#"import {{ defineApp }} from "@vm/sdk";
import manifest from "../manifest.ts";
import {{ items, movements }} from "../resources/stock/schema.ts";

export default defineApp(manifest, {{
  async fetch(_request, ctx) {{
    const db = ctx.user().db("stock");
    {statement}
    return Response.json({{}});
  }},
}});
"#
    )
}

/// The errors `tsc --pretty false` printed, each its first line and the
/// indented lines that go on with its message.
fn errors_of(printed: &str) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();
    for line in printed.lines() {
        match errors.last_mut() {
            Some(error) if line.starts_with(' ') => {
                error.push('\n');
                error.push_str(line);
            }
            _ if line.trim().is_empty() => {}
            _ => errors.push(line.to_owned()),
        }
    }
    errors
}

/// Writes each statement of [`REFUSED`] into the project in `dir`, a module
/// of its own beside the application code, and checks that `tsc` refuses
/// each once, with its code and for its reason, and reports nothing else.
fn assert_each_statement_is_refused(dir: &Path) {
    for refused in &REFUSED {
        fs::write(
            dir.join("src").join(refused.module),
            module_with(refused.statement),
        )
        .unwrap();
    }
    let checked = type_check(dir);
    assert_ne!(
        checked.code,
        Some(0),
        "expected `tsc` to refuse the statements of REFUSED\n{}",
        checked.describe()
    );
    let errors = errors_of(&checked.stdout);
    assert_eq!(
        errors.len(),
        REFUSED.len(),
        "expected one error for each statement of REFUSED and no other\n{}",
        checked.describe()
    );
    for refused in &REFUSED {
        let at = format!("src/{}(", refused.module);
        let theirs: Vec<&String> = errors.iter().filter(|e| e.contains(&at)).collect();
        let code = format!("error {}:", refused.code);
        assert!(
            theirs.len() == 1 && theirs[0].contains(&code) && theirs[0].contains(refused.because),
            "expected `{}` refused once with {} because {:?}, got {theirs:#?}\n{}",
            refused.statement,
            refused.code,
            refused.because,
            checked.describe()
        );
    }
}

/// Sends a project built from `dir` as a Version, then `GET`s each route as
/// [`rita`] and returns the bodies.
fn run_routes(stock: &Stock, dir: &std::path::Path) -> Vec<(String, Value)> {
    let built = build(dir).unwrap_or_else(|problem| panic!("{problem}"));
    install(&stock.scenario.vm, &built);
    ["/items", "/open", "/accounts", "/unsupported"]
        .iter()
        .map(|route| {
            let response = stock
                .scenario
                .vm
                .request(&built.name, route)
                .as_user(&rita().in_groups(&[READERS]))
                .timeout(SDK_REQUEST_TIMEOUT)
                .send();
            if response.status != 200 {
                stock.scenario.vm.fail(&format!(
                    "expected `200` from {route}, got\n{}",
                    response.describe()
                ));
            }
            ((*route).to_owned(), response.json())
        })
        .collect()
}

/// What the routes answer over the fixture's rows.
fn expected_rows() -> Vec<(String, Value)> {
    vec![
        (
            "/items".to_owned(),
            json!({ "rows": [
                { "id": 1, "site": "north", "label": "Bolts", "status": "open", "price": "1.50" },
                { "id": 2, "site": "south", "label": "Nuts", "status": "in progress", "price": null },
                { "id": 3, "site": "north", "label": "Gears", "status": "closed", "price": "12.00" },
            ] }),
        ),
        (
            "/open".to_owned(),
            json!({ "rows": [ { "id": 1, "status": "open" }, { "id": 2, "status": "in progress" } ] }),
        ),
        (
            "/accounts".to_owned(),
            json!({ "rows": [ { "name": "Acme", "tier": "gold" }, { "name": "Globex", "tier": "bronze" } ] }),
        ),
        (
            "/unsupported".to_owned(),
            json!({ "rows": [ { "id": 1, "area": "((0,0),(1,0),(1,1))" }, { "id": 2, "area": null } ] }),
        ),
    ]
}

#[test]
fn the_pulled_definition_compiles_and_typed_queries_type_check_against_it() {
    let stock = Stock::ready();
    let project = copy_project(PROJECT);
    fs::remove_dir_all(project.path("resources/stock")).unwrap();
    let machine = Machine::new();
    machine.sign_in(&stock.scenario.vm, &rita().in_groups(&[READERS]));
    machine
        .run(&[
            "pull",
            STOCK,
            "--project",
            project.dir.to_str().unwrap(),
            "--json",
        ])
        .ok_json();
    let pulled = fs::read_to_string(project.path("resources/stock/schema.ts")).unwrap();
    for table in ["bins", "crews", "members"] {
        assert!(
            pulled.contains(&format!("pgTable(\"{table}\"")),
            "the harness's own check: expected the tables that refer to themselves and to each other in what was pulled"
        );
    }
    let checked = type_check(&project.dir);
    assert_eq!(
        checked.code,
        Some(0),
        "expected the project, with the pulled definition (tables that refer to themselves and to each other included), to type-check under its tsconfig.json (application code and src/typed.ts included)\n{}\nthe pulled definition:\n{}",
        checked.describe(),
        fs::read_to_string(project.path("resources/stock/schema.ts")).unwrap_or_default()
    );
    assert_each_statement_is_refused(&project.dir);
}

#[test]
fn a_version_built_from_the_pulled_definition_reads_the_fixture_database() {
    let stock = Stock::ready();
    let project = copy_project(PROJECT);
    fs::remove_dir_all(project.path("resources/stock")).unwrap();
    let machine = Machine::new();
    machine.sign_in(&stock.scenario.vm, &rita().in_groups(&[READERS]));
    machine
        .run(&[
            "pull",
            STOCK,
            "--project",
            project.dir.to_str().unwrap(),
            "--json",
        ])
        .ok_json();
    assert_eq!(run_routes(&stock, &project.dir), expected_rows());
}

/// The harness's own check, which holds today: the fixture project, with
/// its hand-written definition of the same fixture database, type-checks;
/// the statements of [`REFUSED`] are refused against it, each for its
/// reason (each check bites); and built and sent as a Version, it reads the
/// fixture database as the tests above expect.
#[test]
fn harness_the_hand_written_definition_type_checks_and_reads_the_fixture_database() {
    let checked = type_check(&fixture_project(PROJECT));
    assert_eq!(checked.code, Some(0), "{}", checked.describe());

    let project = copy_project(PROJECT);
    assert_each_statement_is_refused(&project.dir);

    let wrong = copy_project(PROJECT);
    let typed = fs::read_to_string(wrong.path("src/typed.ts")).unwrap();
    fs::write(
        wrong.path("src/typed.ts"),
        typed.replace(
            "Equal<typeof site.area, unknown>",
            "Equal<typeof site.area, string | null>",
        ),
    )
    .unwrap();
    let failing = type_check(&wrong.dir);
    assert_ne!(
        failing.code,
        Some(0),
        "expected the check that a column is typed `unknown` to bite\n{}",
        failing.describe()
    );

    let stock = Stock::ready();
    assert_eq!(
        run_routes(&stock, &fixture_project(PROJECT)),
        expected_rows()
    );
}

#[test]
fn a_foreign_key_to_a_partition_is_in_the_fingerprint_not_the_definition_and_an_enum_with_no_label_is_unsupported()
 {
    let stock = Stock::ready();
    stock.db().superuser().batch(
        "CREATE TYPE no_labels AS ENUM ();
         CREATE TABLE reading_notes (id integer PRIMARY KEY, site_id integer, taken_on date, kind no_labels);",
    );
    let before = stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
    let listed = before["unsupported"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["table"] == json!("reading_notes"))
        .cloned();
    assert_eq!(
        listed,
        Some(
            json!({ "schema": "public", "table": "reading_notes", "column": "kind", "type": "public.no_labels" })
        ),
        "expected the column of an enum with no label listed as unsupported, got {}",
        before["unsupported"]
    );
    stock.db().superuser().batch(
        "ALTER TABLE reading_notes ADD CONSTRAINT reading_notes_partition_fkey
           FOREIGN KEY (site_id, taken_on) REFERENCES readings_2025 (site_id, taken_on)",
    );
    let after = stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
    assert_ne!(
        after["fingerprint"], before["fingerprint"],
        "expected a foreign key to a partition to change the fingerprint"
    );
    let ts = after["schema_ts"].as_str().unwrap();
    assert!(
        !ts.contains("readings_2025") && !ts.contains("reading_notes_partition_fkey"),
        "expected the foreign key to a partition not in the definition, got\n{ts}"
    );
    assert_eq!(
        blackbox::structure::without_second_line(ts),
        blackbox::structure::without_second_line(before["schema_ts"].as_str().unwrap()),
        "expected the definition unchanged but for its second line"
    );
    // And the project with it type-checks.
    let project = copy_project(PROJECT);
    fs::remove_dir_all(project.path("resources/stock")).unwrap();
    let machine = Machine::new();
    machine.sign_in(&stock.scenario.vm, &rita().in_groups(&[READERS]));
    machine
        .run(&[
            "pull",
            STOCK,
            "--project",
            project.dir.to_str().unwrap(),
            "--json",
        ])
        .ok_json();
    let checked = type_check(&project.dir);
    assert_eq!(checked.code, Some(0), "{}", checked.describe());
}
