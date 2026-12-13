//! Application Secrets, through the public API. Values in these tests are
//! fresh dummy markers, never credentials used to sign in to the program.

use crate::Vm;
use crate::http::Response;
use crate::people::{administrator, installer};
use crate::sealed::{Markers, old_form_password};
use crate::tool::windows_in;
use serde_json::{Value, json};

pub const APP: &str = "transcriber";
pub const NAME: &str = "speech";

pub fn create(vm: &Vm, app: &str) {
    vm.api_as(&installer())
        .create_application(app)
        .expect_status(201);
}

pub fn collection(app: &str) -> String {
    format!("/v1/applications/{app}/secrets")
}

pub fn path(app: &str, name: &str) -> String {
    format!("{}/{name}", collection(app))
}

pub fn remove(vm: &Vm, app: &str, name: &str) -> Response {
    vm.api_as(&administrator())
        .request(&path(app, name))
        .method("DELETE")
        .send()
}

/// Find the binding table from its metadata, without naming the schema
/// step, table, or the column or representation chosen for the sealed value.
/// Only the tests of a locked or externally changed row need this.
pub fn binding_table(sql: &crate::sql::Sql) -> String {
    let tables = sql.batch(
        "SELECT quote_ident(table_schema) || '.' || quote_ident(table_name)
           FROM information_schema.columns
          WHERE table_schema NOT IN ('pg_catalog', 'information_schema')
          GROUP BY table_schema, table_name
         HAVING array_agg(column_name::text) @> ARRAY['application_id','name','host','kind']",
    );
    assert_eq!(
        tables.len(),
        1,
        "expected one table of Application bindings"
    );
    tables[0][0].clone().unwrap()
}

pub struct Dummy(String);

impl Dummy {
    pub fn fresh() -> Self {
        Self(old_form_password())
    }

    pub fn value(&self) -> &str {
        &self.0
    }

    pub fn markers(&self) -> Markers {
        Markers::default()
            .and("dummy Secret", self.value())
            .and("start", self.0.get(..16).unwrap())
            .and("end", self.0.get(48..).unwrap())
    }

    pub fn absent(&self, source: &str, text: &str) {
        let found = self.markers().found_in(text);
        assert!(found.is_empty(), "{source} contains {found:?}");
        let fragments = windows_in(&[(source.to_owned(), text.to_owned())], self.value());
        assert!(fragments.is_empty(), "{fragments:?}");
    }

    pub fn absent_from_log(&self, vm: &Vm) {
        for line in vm.lines() {
            self.absent("program log", &line.raw);
        }
    }

    pub fn body(&self, host: &str, kind: &str) -> Value {
        json!({"host":host,"kind":kind,"value":self.value()})
    }

    pub fn put(&self, vm: &Vm, app: &str, name: &str, host: &str, kind: &str) -> Response {
        let response = vm
            .api_as(&administrator())
            .request(&path(app, name))
            .method("PUT")
            .json(&self.body(host, kind))
            .send();
        self.absent("PUT answer", &response.text());
        response
    }

    pub fn set(&self, vm: &Vm, app: &str, name: &str, host: &str, kind: &str) {
        let response = self.put(vm, app, name, host, kind);
        assert_eq!(
            response.expect_status(200).json(),
            json!({"name":name,"host":host,"kind":kind})
        );
    }
}
