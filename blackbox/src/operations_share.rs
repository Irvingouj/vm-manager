//! What the tests of an Application's share of the operations under way
//! share (CONTRACT.md, "Limits per request: An Application's share of the
//! operations under way"): Applications of `transactions.js`, each with 8
//! Resources of its own over the shared database, and the 64 statements
//! that fill an Application's share, all running at once in the database.
//!
//! A Resource's read connections are 8 (seen in `limits_races.rs`), so 64
//! statements on one Application's 8 Resources all run, none waiting for a
//! connection (a statement waiting for one would give its place back at its
//! own 5 seconds).

use std::thread;

use crate::Response;
use crate::people::wanda;
use crate::scenario::{READERS, WRITERS};
use crate::transactions::{Target, Txs, install, outside, together};
use crate::vm::VmOptions;
use serde_json::Value;

/// A statement that holds its place 8 seconds (below `statement-time`'s 10).
pub const HOLDS: &str = "select 1 as one from pg_sleep(8)";

/// The program with `applications` Applications.
pub struct Fill {
    pub t: Txs,
    /// `ops-<n>`.
    pub names: Vec<String>,
    /// Each Application's 8 Resources, `ops_r<8n>` to `ops_r<8n+7>`, read,
    /// granted to [`READERS`].
    pub resources: Vec<Vec<String>>,
}

/// Starts the program with `options` and `applications` Applications of
/// `transactions.js` named `ops-<n>`, each declaring its 8 Resources.
pub fn start(options: &VmOptions, applications: usize) -> Fill {
    let t = Txs::start_with(options);
    let names: Vec<String> = (0..applications).map(|n| format!("ops-{n}")).collect();
    let mut resources = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let own: Vec<String> = (0..8).map(|k| format!("ops_r{}", n * 8 + k)).collect();
        for r in &own {
            t.scenario.register(r);
            t.scenario.grant(r, READERS, "read");
        }
        let declared: Vec<(&str, &str)> = own.iter().map(|r| (r.as_str(), "read")).collect();
        install(t.vm(), name, &declared);
        resources.push(own);
    }
    Fill {
        t,
        names,
        resources,
    }
}

/// The 64 statements of `application` on its 8 `resources`: 8 requests of
/// 8 made together, each request's 8 on the 8 Resources, as a member of
/// both [`WRITERS`] and [`READERS`].
pub fn hold_64<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    t: &'scope Txs,
    application: &'scope str,
    resources: &'scope [String],
) -> Vec<thread::ScopedJoinHandle<'scope, Response>> {
    (0..8)
        .map(|_| {
            scope.spawn(move || {
                let steps: Vec<Value> = resources
                    .iter()
                    .map(|r| outside("query", Target::Shared(r), HOLDS))
                    .collect();
                t.send(
                    &wanda().in_groups(&[WRITERS, READERS]),
                    application,
                    &[together(&steps)],
                )
            })
        })
        .collect()
}

/// Fails unless every one of the held statements was answered its row.
pub fn assert_held_answered(held: Vec<thread::ScopedJoinHandle<'_, Response>>, context: &str) {
    for handle in held {
        let response = handle.join().unwrap();
        let answers = response.json()["answers"][0].clone();
        let all_ok = answers
            .as_array()
            .is_some_and(|a| a.iter().all(|x| x["ok"].is_object()));
        assert!(all_ok, "{context}: the held statements answered: {answers}");
    }
}
