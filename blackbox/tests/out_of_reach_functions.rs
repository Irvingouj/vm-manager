//! The function-matrix test builds about 292 case Applications and their own
//! databases; the shared test Postgres keeps each database until the test
//! binary exits, so it lives in its own test binary and Postgres lifetime
//! instead of accumulating with the other `out_of_reach_attacks` cases.

use blackbox::history::vm_functions;
use blackbox::out_of_reach::{
    Answers, Case, assert_seeded_log, failed, fill, install_seeded_logged, run_cases, start,
};
use blackbox::own_database::ident;

const DENIED: Answers = &[failed("42501")];

#[test]
fn a_migration_cannot_replace_alter_take_over_or_drop_a_function_of_vm() {
    let own = start();
    // The functions of vm are the same in every own database: read them
    // from one.
    let (probe, probe_evidence) = install_seeded_logged(&own, "probe");
    let functions = vm_functions(&probe);
    assert!(
        !functions.is_empty(),
        "the harness's own check: expected functions in schema vm (vm.identity() at least)"
    );
    let mut cases = Vec::new();
    for function in functions {
        let signature = function.signature.clone();
        let renamed = ident(&format!("{}_gone", function.name));
        let statements: Vec<(&'static str, String)> = vec![
            (
                "owner",
                format!("ALTER FUNCTION {signature} OWNER TO {{o}}"),
            ),
            ("drop", format!("DROP FUNCTION {signature} CASCADE")),
            (
                "rename",
                format!("ALTER FUNCTION {signature} RENAME TO {renamed}"),
            ),
            ("reset", format!("ALTER FUNCTION {signature} RESET ALL")),
            (
                "search-path",
                format!("ALTER FUNCTION {signature} SET search_path = public, pg_catalog"),
            ),
            (
                "invoker",
                format!("ALTER FUNCTION {signature} SECURITY INVOKER"),
            ),
            (
                "comment",
                format!("COMMENT ON FUNCTION {signature} IS 'mine'"),
            ),
        ];
        for (what, statement) in statements {
            let name: &'static str =
                Box::leak(format!("{what}-{}", function.name.replace('_', "-")).into_boxed_str());
            cases.push(Case::statements(name, DENIED, move |db| {
                vec![fill(&statement, db)]
            }));
        }
        let replacement = if function.returns == "trigger" {
            Some(format!(
                "CREATE OR REPLACE FUNCTION {signature} RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN RETURN NULL; END $f$"
            ))
        } else if function.name == "identity" && function.arguments.is_empty() {
            Some("CREATE OR REPLACE FUNCTION vm.identity() RETURNS TABLE (user_id text, application text, actor text, request text) LANGUAGE sql AS $f$ SELECT 'mallory', 'board', 'user', 'forged' $f$".to_owned())
        } else {
            None
        };
        if let Some(statement) = replacement {
            let name: &'static str =
                Box::leak(format!("replace-{}", function.name.replace('_', "-")).into_boxed_str());
            cases.push(Case::statements(name, DENIED, move |_| {
                vec![statement.clone()]
            }));
        }
    }
    let mut applications = vec!["probe".to_owned()];
    applications.extend((0..cases.len()).map(|i| format!("functions-{i}")));
    let function_evidence = run_cases(&own, "functions", cases);
    let mut evidence = vec![probe_evidence];
    evidence.extend(function_evidence);
    assert_seeded_log(&own, &applications, &evidence, "after the function cases");
}
