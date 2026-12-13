//! This file runs alone because statement logging is instance-wide.

use std::time::Duration;

use blackbox::admin;
use blackbox::people::administrator;
use blackbox::postgres::shared;
use blackbox::sealed::Dump;
use blackbox::secrets::{APP, Dummy, NAME, create, remove};
use blackbox::server_log::{entries, log_everything, sent_by};
use blackbox::wait;
use blackbox::{Response, Vm};

const HOST: &str = "sealed-marker.example.com";

fn assert_audited(vm: &Vm, answer: &Response) {
    let records = vm.records_of(answer);
    let actor = administrator();
    assert!(
        records.all.iter().any(|record| {
            let fields = record.as_object().unwrap();
            record["event"] != "request"
                && fields.values().any(|v| v == APP)
                && fields.values().any(|v| v == NAME)
                && fields.values().any(|v| v == actor.id.as_str())
                && !record.to_string().contains(HOST)
        }),
        "expected an audit record with the administrator, Application and Secret name"
    );
}

#[test]
fn set_rotate_and_remove_are_audited_without_clear_values_in_storage_or_statements() {
    log_everything(shared());
    let vm = admin::start();
    create(&vm, APP);
    let first = Dummy::fresh();
    let next = Dummy::fresh();
    for key in [&first, &next] {
        let answer = key.put(&vm, APP, NAME, HOST, "bearer");
        assert_audited(&vm, answer.expect_status(200));
        let dump = Dump::of(vm.platform());
        assert!(
            dump.text().contains(HOST),
            "the dump must include the binding"
        );
        for marker in [&first, &next] {
            assert!(
                dump.where_found(&marker.markers()).is_empty(),
                "credential in platform dump"
            );
        }
    }
    assert_audited(&vm, remove(&vm, APP, NAME).expect_status(200));
    let db = vm.platform();
    assert!(
        wait::eventually(Duration::from_secs(5), || {
            sent_by(&entries(shared()), db.name(), db.role())
                .iter()
                .filter(|s| s.as_sql().contains(HOST))
                .count()
                >= 2
        }),
        "the server log must show both writes with their parameters"
    );
    for marker in [&first, &next] {
        marker.absent_from_log(&vm);
        for entry in entries(shared()).iter().filter(|e| e.database == db.name()) {
            marker.absent("Postgres server log", &entry.text);
        }
    }
}
