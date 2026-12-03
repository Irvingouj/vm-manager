//! Microsoft Entra ID is asked (CONTRACT.md, "Asking the directory for a
//! person's Groups: How each directory is asked"), against the rig's Graph
//! stand-in, with the person's own access token: with `when-elsewhere` a
//! person whose token holds its Groups is `read` and Graph is not asked,
//! one whose token says elsewhere is asked and their Groups are the
//! answer's Groups by object id (other types left out, pages followed),
//! state `asked`; with `always` everyone is asked and the claim is not
//! read; a Grant to an object id reaches them and `through` names it; at a
//! renewal Graph is asked again.
//!
//! Red now: no connection takes `directory`, so nothing is asked.

use std::time::Instant;

use blackbox::directory::{
    DirGroup, GRAPH_PATH, Reply, elsewhere, entra_world, grant_to_group, groups_of, holding,
    register, state_of, your_access,
};
use blackbox::sessions::{ADA, Installation, wait_past};
use blackbox::tool::bearer;
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn when_elsewhere_asks_graph_only_for_a_person_whose_token_says_elsewhere() {
    // Red now: nothing is asked; `far` signs in `elsewhere` with no Groups.
    let (at, graph) = entra_world(
        &[holding("claimed", &["c-group"]), elsewhere("far")],
        None,
        &[],
    );
    graph.reply(
        "far",
        Reply::paged(
            &[
                DirGroup::group("g-1", "Finance"),
                DirGroup::role("r-1", "Global Reader"),
                DirGroup::unnamed("g-2"),
            ],
            2,
        ),
    );
    let claimed = at.tool_credential_for("claimed");
    let far = at.tool_credential_for("far");
    assert!(
        graph.asked_for("claimed").is_empty(),
        "the claim holds them"
    );
    assert!(graph.asked_for(ADA).is_empty(), "Ada's token holds hers");
    assert_eq!(groups_of(&at, &claimed), ["c-group"]);
    assert_eq!(state_of(&at, &claimed), "read");
    let asked = graph.asked_for("far");
    assert_eq!(asked.len(), 2, "both pages: {asked:?}");
    assert!(asked.iter().all(|a| a.bearer_known && a.path == GRAPH_PATH));
    assert_eq!(asked[0].query_param("$select"), Some("id,displayName"));
    assert_eq!(asked[0].query_param("$top"), Some("999"));
    assert_eq!(groups_of(&at, &far), ["g-1", "g-2"], "Groups only, by id");
    assert_eq!(state_of(&at, &far), "asked");
}

#[test]
fn an_empty_answer_is_asked_with_no_groups() {
    // Red now: the state is `elsewhere`.
    let (at, graph) = entra_world(&[elsewhere("lonely")], Some("when-elsewhere"), &[]);
    graph.reply("lonely", Reply::none());
    let lonely = at.tool_credential_for("lonely");
    assert_eq!(graph.asked_for("lonely").len(), 1);
    assert!(groups_of(&at, &lonely).is_empty());
    assert_eq!(state_of(&at, &lonely), "asked");
}

#[test]
fn always_asks_everyone_and_does_not_read_the_claim() {
    // Red now: nothing is asked; the claim's Group is read.
    let (at, graph) = entra_world(&[holding("claimed", &["c-group"])], Some("always"), &[]);
    graph.reply("claimed", Reply::objects(&[DirGroup::group("g-9", "Nine")]));
    let claimed = at.tool_credential_for("claimed");
    assert_eq!(graph.asked_for("claimed").len(), 1);
    assert_eq!(groups_of(&at, &claimed), ["g-9"], "the claim is ignored");
    assert_eq!(state_of(&at, &claimed), "asked");
    at.tool_credential_for(ADA);
    assert!(!graph.asked_for(ADA).is_empty(), "everyone is asked");
}

/// The Operation log's `structure` entries of `user`, read by `admin`.
fn structure_entries(at: &Installation, admin: &str, user: &str) -> Vec<Value> {
    let answer = bearer(&at.vm, "/v1/operation-log?limit=1000", admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e["operation"] == "structure" && e["user"] == user)
        .collect()
}

#[test]
fn a_grant_to_an_object_id_reaches_the_person_and_through_names_it() {
    // Red now: `far` has no Groups, so the Grant does not reach them.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    let far = at.tool_credential_for("far");
    assert_eq!(your_access(&at, &far, "ledger"), "read");
    let pulled = bearer(&at.vm, "/v1/resources/ledger/structure", &far).send();
    assert_eq!(pulled.status, 200, "{}", pulled.describe());
    let entries = structure_entries(&at, &admin, "far");
    let [entry] = entries.as_slice() else {
        panic!("one `structure` entry of far: {entries:?}");
    };
    assert_eq!(entry["through"]["group"], "g-1", "{entry}");
    assert_eq!(entry["through"]["source"], "directory", "{entry}");
}

#[test]
fn at_a_renewal_graph_is_asked_again_and_one_taken_out_loses_the_grant() {
    // Red now: nothing is asked.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &["--session-renewal", "3"]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    let far = at.tool_credential_for("far");
    let signed_in = Instant::now();
    assert_eq!(your_access(&at, &far, "ledger"), "read");
    let before = graph.asked_for("far").len();
    graph.reply("far", Reply::none());
    // Within the renewal's time, the Groups read at the sign-in hold.
    if signed_in.elapsed() < Duration::from_secs(2) {
        assert_eq!(your_access(&at, &far, "ledger"), "read");
    }
    wait_past(signed_in, Duration::from_secs(3));
    assert_eq!(
        your_access(&at, &far, "ledger"),
        json!(null),
        "taken out of g-1 in the directory: gone at the renewal"
    );
    assert!(
        graph.asked_for("far").len() > before,
        "asked again at the renewal"
    );
}
