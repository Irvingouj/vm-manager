//! The drift report (ADR 0004). Only a successful pull observes a structure.

use blackbox::api::{marked_bundle, version_body_declaring};
use blackbox::deploy::{
    BUILDERS, Deployed, READS_INCIDENTS_TS, commit_all, deploy, init_repository, signed_in,
};
use blackbox::people::{administrator, alice, rita};
use blackbox::scenario::{READERS, RESOURCE, Scenario};
use blackbox::structure::{pull, pull_into};
use blackbox::tool::signed_in_as;
use blackbox::{Api, assert_api_error};
use serde_json::{Value, json};

const ADMIN: &str = "/v1/admin/drift";
const SHOP: &str = "/v1/applications/shop/drift";

fn observe(s: &Scenario, resource: &str) -> Value {
    let reader = s.vm.api_as(&rita().in_groups(&[READERS]));
    pull(&reader, resource).expect_status(200).json()["fingerprint"].clone()
}

fn report(api: &Api<'_>, path: &str) -> Value {
    api.get(path).expect_status(200).json()
}

fn page(entries: Value) -> Value {
    let mut page = json!({"next":null});
    page["entries"] = entries;
    page
}

fn publish(s: &Scenario, app: &str, built: &Value, number: u64) {
    let owner = s.vm.api_as(&alice());
    if number == 1 {
        owner.create_application(app).expect_status(201);
    }
    let mut body = version_body_declaring(&marked_bundle(app), &[(RESOURCE, "read")]);
    body["structures"] = json!({"devops":built});
    let version = owner.send_version(app, &body).expect_status(201).json();
    assert_eq!(version["number"], number);
}

fn finding(app: &str, built: &Value, current: &Value, changes: &[Value]) -> Value {
    let breaking = changes.iter().any(|change| change["breaking"] == true);
    json!({"application":app, "version":1, "resource":RESOURCE, "built":built,
        "current":current, "changes":changes, "breaking":breaking, "more":0})
}

fn change(table: &str, column: Option<&str>, kind: &str) -> Value {
    json!({"schema":"public", "table":table, "column":column, "change":kind,
        "breaking":matches!(kind, "removed" | "retyped")})
}

#[test]
fn unknown_path_help_lists_both_drift_routes() {
    let vm = blackbox::scenario::vm();
    let missing = vm.api_as(&administrator()).get("/v1/unknown");
    assert_api_error(&missing, 404, "not-found");
    let body = missing.json();
    let help = body["error"]["message"].as_str().unwrap();
    for pattern in [ADMIN, "/v1/applications/<name>/drift"] {
        assert!(help.contains(pattern), "missing {pattern} in {help}");
    }
}

#[test]
fn both_drift_routes_allow_only_get() {
    let vm = blackbox::scenario::vm();
    let owner = vm.api_as(&alice());
    owner.create_application("shop").expect_status(201);
    let admin = vm.api_as(&administrator());
    for (api, path) in [(&admin, ADMIN), (&owner, SHOP)] {
        for method in ["POST", "OPTIONS", "HEAD"] {
            let response = api.request(path).method(method).send();
            if method == "HEAD" {
                response.expect_status(405);
            } else {
                assert_api_error(&response, 405, "method-not-allowed");
            }
            assert_eq!(response.headers_named("allow"), ["GET"], "{method} {path}");
        }
    }
}

#[test]
fn serving_versions_follow_pulls_redeploys_disable_and_go_back_across_restart() {
    let mut s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    publish(&s, "desk", &built, 1);
    s.install("unrelated", "honest.js", &[]);
    // Scenario::ready also has board, declaring devops without a fingerprint.
    let original = s.admin().get_version("shop", 1).expect_status(200).json();
    s.db.superuser()
        .batch("ALTER TABLE incidents DROP COLUMN severity");
    assert_api_error(&pull(&s.vm.api_as(&alice()), RESOURCE), 403, "no-grant");
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    let current = observe(&s, RESOURCE);
    assert_ne!(built, current);
    s.vm = s.vm.restart();
    let changes = [change("incidents", Some("severity"), "removed")];
    let desk = finding("desk", &built, &current, &changes);
    let shop = finding("shop", &built, &current, &changes);
    let before = s.db.statements();
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk, shop])));
    assert_eq!(report(&s.admin(), SHOP), page(json!([shop])));
    assert_eq!(
        report(&s.admin(), "/v1/applications/board/drift"),
        page(json!([])),
        "a legacy Version that omitted structures has no fingerprint to compare"
    );
    assert_eq!(
        s.db.statements(),
        before,
        "reports queried the shared database"
    );
    assert_eq!(
        s.vm.get_as(&alice(), "shop", "/").expect_status(200).json()["marker"],
        "shop"
    );
    publish(&s, "shop", &current, 2);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk])));
    s.admin()
        .post("/v1/applications/shop/disable", &json!({}))
        .expect_status(200);
    s.vm.api_as(&alice())
        .post("/v1/applications/shop/go-back", &json!({"from":2,"to":1}))
        .expect_status(200);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk, shop])));
    assert_eq!(s.admin().get_version("shop", 1).json(), original);
}

#[test]
fn changes_match_objects_by_schema_and_name_and_keep_expressions_and_hidden_objects_private() {
    let s = Scenario::ready();
    let sql = s.db.superuser();
    sql.batch(&format!(
        "CREATE SCHEMA east;
        CREATE TABLE east.items (price numeric(6,2), stable text);
        CREATE TABLE items (price numeric(6,2), stable text);
        CREATE TABLE old_table (a int, b text);
        CREATE TABLE converted (id int);
        GRANT USAGE ON SCHEMA east TO {0};
        GRANT SELECT ON east.items, items, old_table, converted TO {0}",
        s.db.reader.role
    ));
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    sql.batch(&format!(
        "ALTER TABLE east.items ALTER COLUMN price TYPE numeric(9,2);
        ALTER TABLE items ADD COLUMN note text;
        ALTER TABLE items ALTER COLUMN stable SET DEFAULT 'private-expression';
        DROP TABLE old_table;
        CREATE TABLE new_table (a int, b text);
        DROP TABLE converted;
        CREATE VIEW converted AS SELECT 1 AS id;
        CREATE TABLE invisible_object (secret text);
        GRANT SELECT ON new_table, converted TO {}",
        s.db.reader.role
    ));
    let current = observe(&s, RESOURCE);
    let mut price = change("items", Some("price"), "retyped");
    price["schema"] = json!("east");
    let expected = [
        price,
        change("items", Some("note"), "added"),
        change("items", Some("stable"), "changed"),
        change("old_table", None, "removed"),
        change("new_table", None, "added"),
        change("converted", None, "retyped"),
    ];
    let actual = report(&s.admin(), ADMIN);
    // The contract orders entries, but leaves the order within a change list open.
    let changes = actual["entries"][0]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), expected.len(), "{changes:?}");
    for item in &expected {
        assert!(changes.contains(item), "missing {item} in {changes:?}");
    }
    assert_eq!(
        actual,
        page(json!([finding("shop", &built, &current, changes)]))
    );
    let machine = signed_in_as(&s.vm, &administrator());
    assert_eq!(machine.run(&["admin", "drift", "--json"]).ok_json(), actual);
    let words = machine.run(&["admin", "drift"]);
    words.expect_code(0);
    for term in [
        "shop",
        "devops",
        "breaking",
        "east",
        "price",
        "old_table",
        "new_table",
        "stable",
        "converted",
    ] {
        assert!(
            words.stdout.to_lowercase().contains(term),
            "{}",
            words.describe()
        );
    }
    for private in [
        "private-expression",
        "invisible_object",
        "Disk full on db-7",
        s.db.reader.password(),
    ] {
        assert!(!words.stdout.contains(private) && !words.stderr.contains(private));
    }
}

#[test]
fn group_contributors_need_a_current_grant_for_details_and_sharing_is_insufficient() {
    let s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let owner = s.vm.api_as(&alice());
    owner.share_with_everyone("shop");
    owner
        .post(
            "/v1/applications/shop/contributors",
            &json!({"add":[{"group":"maintainers"}]}),
        )
        .expect_status(200);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN district text");
    let current = observe(&s, RESOURCE);
    let shared = s.vm.api_as(&rita().in_groups(&[READERS]));
    assert_api_error(&shared.get(SHOP), 403, "not-a-contributor");
    assert_api_error(
        &shared.get(&format!("{SHOP}?after=bad")),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &shared.get("/v1/applications/missing/drift"),
        404,
        "not-found",
    );
    assert_api_error(&owner.get(ADMIN), 403, "not-an-administrator");
    let member = rita().in_groups(&["maintainers"]);
    let api = s.vm.api_as(&member);
    let machine = signed_in_as(&s.vm, &member);
    let hidden = page(
        json!([{"application":"shop","version":1,"resource":RESOURCE,"built":built,
        "current":null,"breaking":null,"changes":null,"more":null}]),
    );
    assert_eq!(report(&owner, SHOP), hidden);
    s.grant(RESOURCE, "maintainers", "structure");
    let full = page(json!([finding(
        "shop",
        &built,
        &current,
        &[change("incidents", Some("district"), "added")]
    )]));
    assert_eq!(report(&api, SHOP), full);
    assert_eq!(machine.run(&["drift", "shop", "--json"]).ok_json(), full);
    let words = machine.run(&["drift", "shop"]);
    assert!(words.expect_code(0).stdout.contains("district"));
    blackbox::resources::revoke(&s.admin(), RESOURCE, "maintainers").expect_status(200);
    assert_eq!(report(&api, SHOP), hidden);
    assert_eq!(machine.run(&["drift", "shop", "--json"]).ok_json(), hidden);
    let words = machine.run(&["drift", "shop"]);
    let text = words.expect_code(0).stdout.to_lowercase();
    assert!(
        text.contains(RESOURCE)
            && ["grant", "access", "unavailable", "hidden"]
                .iter()
                .any(|word| text.contains(word)),
        "{text}"
    );
    assert!(!text.contains("district") && !text.contains(current.as_str().unwrap()));
    assert_eq!(report(&s.admin(), ADMIN), full);
}

#[test]
fn client_fingerprints_supply_neither_an_observation_nor_a_baseline() {
    let s = Scenario::ready();
    let built = json!(format!("sha256:{}", "a".repeat(64)));
    publish(&s, "shop", &built, 1);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    let current = observe(&s, RESOURCE);
    let gap = page(
        json!([{"application":"shop","resource":RESOURCE,"version":1,"built":built,
        "current":current,"breaking":null,"changes":null,"more":null}]),
    );
    assert_eq!(report(&s.admin(), ADMIN), gap);
    let machine = signed_in_as(&s.vm, &administrator());
    let words = machine.run(&["admin", "drift"]);
    let text = words.expect_code(0).stdout.to_lowercase();
    assert!(
        text.contains(RESOURCE)
            && [
                "unknown",
                "unavailable",
                "baseline",
                "missing",
                "not saved",
                "no saved"
            ]
            .iter()
            .any(|word| text.contains(word)),
        "{text}"
    );
}

#[test]
fn a_deploy_pull_updates_other_applications_and_preserves_each_builds_baseline() {
    let s = Scenario::ready();
    s.grant(RESOURCE, BUILDERS, "read");
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let machine = signed_in(&s.vm);
    let project = blackbox::project::checked_project("drift-deploy");
    project.write(
        "manifest.ts",
        &blackbox::local::declaring("desk", &[(RESOURCE, "read")]),
    );
    project.write("src/index.ts", READS_INCIDENTS_TS);
    pull_into(&machine, &project.dir, RESOURCE);
    init_repository(&project.dir);
    commit_all(&project.dir, "initial structure");
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN region text");
    let deployed = Deployed::of(&deploy(&machine, &project.dir, &[]));
    let middle = &deployed.structures[RESOURCE];
    assert_ne!(*middle, built);
    let added = change("incidents", Some("region"), "added");
    assert_eq!(
        report(&s.admin(), ADMIN),
        page(json!([finding(
            "shop",
            &built,
            middle,
            std::slice::from_ref(&added)
        )]))
    );
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN district text");
    let current = observe(&s, RESOURCE);
    let district = change("incidents", Some("district"), "added");
    let actual = report(&s.admin(), ADMIN);
    assert_eq!(
        actual["entries"][0],
        finding("desk", middle, &current, std::slice::from_ref(&district))
    );
    let changes = actual["entries"][1]["changes"].as_array().unwrap();
    assert!(changes.len() == 2 && changes.contains(&added) && changes.contains(&district));
    assert_eq!(
        actual,
        page(json!([
            actual["entries"][0],
            finding("shop", &built, &current, changes)
        ]))
    );
}

#[test]
fn pages_continue_inside_one_application_and_skip_equal_fingerprints() {
    let s = Scenario::ready();
    let names: Vec<_> = (0..12).rev().map(|i| format!("db{i:02}")).collect();
    let mut body = version_body_declaring(
        &marked_bundle("shop"),
        &names
            .iter()
            .map(|name| (name.as_str(), "read"))
            .collect::<Vec<_>>(),
    );
    for name in &names {
        s.register(name);
        s.grant(name, READERS, "structure");
        body["structures"][name] = observe(&s, name);
    }
    let owner = s.vm.api_as(&alice());
    owner.create_application("shop").expect_status(201);
    owner.send_version("shop", &body).expect_status(201);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN region text");
    for name in &names {
        if name != "db04" {
            observe(&s, name);
        }
    }
    let machine = signed_in_as(&s.vm, &administrator());
    for (path, mut args) in [
        (ADMIN, vec!["admin", "drift"]),
        (SHOP, vec!["drift", "shop"]),
    ] {
        let first = report(&s.admin(), path);
        let resources: Vec<_> = first["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["resource"].as_str().unwrap())
            .collect();
        assert_eq!(
            resources,
            [
                "db00", "db01", "db02", "db03", "db05", "db06", "db07", "db08", "db09", "db10"
            ]
        );
        assert_eq!(first["next"], "shop:db10");
        assert!(
            machine
                .run(&args)
                .expect_code(0)
                .stdout
                .contains("shop:db10")
        );
        let last = report(&s.admin(), &format!("{path}?after=shop%3Adb10"));
        assert_eq!(last["entries"][0]["resource"], "db11");
        assert_eq!(last, page(json!([last["entries"][0]])));
        args.extend(["--after", "shop:db10", "--json"]);
        assert_eq!(machine.run(&args).ok_json(), last);
        for bad in [
            "shop",
            "shop:",
            ":db01",
            "shop:db01:more",
            "shop:db01&after=shop:db02",
        ] {
            assert_api_error(
                &s.admin().get(&format!("{path}?after={bad}")),
                400,
                "malformed",
            );
        }
    }
}

#[test]
fn the_summary_counts_all_changes_even_when_only_fifty_fit() {
    let s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let additions = (0..55)
        .map(|n| format!("ADD COLUMN extra{n:02} int"))
        .collect::<Vec<_>>()
        .join(", ");
    s.db.superuser().batch(&format!(
        "ALTER TABLE incidents {additions}, DROP COLUMN severity"
    ));
    let current = observe(&s, RESOURCE);
    let actual = report(&s.admin(), ADMIN);
    let changes = actual["entries"][0]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 50);
    let mut possible: Vec<_> = (0..55)
        .map(|n| change("incidents", Some(&format!("extra{n:02}")), "added"))
        .collect();
    possible.push(change("incidents", Some("severity"), "removed"));
    for item in changes {
        let index = possible
            .iter()
            .position(|candidate| candidate == item)
            .expect("unexpected or repeated change");
        possible.swap_remove(index);
    }
    let mut expected = finding("shop", &built, &current, changes);
    expected["breaking"] = json!(true);
    expected["more"] = json!(6);
    assert_eq!(actual, page(json!([expected])));
}
