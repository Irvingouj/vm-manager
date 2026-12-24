//! The single-installation eight-step demonstration (`blackbox/CONTRACT.md`,
//! "One installation, from setup to the Operation log"), as one black-box test
//! on a fresh installation: the real `vibe` program, the real Postgres and a
//! local OIDC provider throughout, with no stand-in sign-in and no platform
//! database records inserted directly.
//!
//! The eight steps run in order on the same installation:
//! 1. start with sign-in unconnected and observe `/v1/installation`;
//! 2. connect OIDC with the setup credential, sign Ada in as a Platform
//!    administrator, register `devops` and grant Group `devops` read;
//! 3. sign Dana in separately, discover `devops`, create `incident-board` from
//!    the real template, copy the reference sources, pull `devops`, generate
//!    the own migration and pass `vibe check`;
//! 4. run that project against local stand-ins, let `builder` add a distinct
//!    local note and see `outsider` refused `no-grant`;
//! 5. commit and deploy that same project as Dana, verify Version 1 serving,
//!    its commit, migration and address, and that no local note was deployed;
//! 6. sign Grace in separately, read the shared open incidents, add and edit a
//!    note, and read its Change history with the exact originating requests;
//! 7. sign Hedy in separately to the Dashboard, find `incident-board` through
//!    Group sharing, open the Dashboard's link without a second provider
//!    authorization, see Grace's edited note, and list the same Application
//!    with Hedy's own tool;
//! 8. refuse Mallory (access, no read Grant) with `no-grant`, install separate
//!    fixture Applications for an undeclared Resource and a forged Trusted
//!    context, verify no extra access and that refused marker SQL never
//!    reaches Postgres, and read the Operation log through `vibe admin
//!    operation-log --json` as Ada to match every gateway request.

use std::collections::{BTreeMap, BTreeSet};

use blackbox::admin;
use blackbox::api::version_body_declaring;
use blackbox::browser::{self, describe_steps};
use blackbox::connection::{self, Connection, SetupCredential};
use blackbox::dashboard;
use blackbox::deploy::{self, Deployed};
use blackbox::expect;
use blackbox::fixture_bundle;
use blackbox::generate::{self, Generated};
use blackbox::http::keys_of;
use blackbox::local::{self, BUILDER, OUTSIDER, Requested};
use blackbox::oidc::{Person, Provider};
use blackbox::project::{self, Report, Tree};
use blackbox::reference;
use blackbox::scenario::{self, Expected, assert_entry};
use blackbox::sdk::TempProject;
use blackbox::sessions::{self, Installation, oidc_options};
use blackbox::shared_database::{self, SharedDatabase};
use blackbox::sharing::{self, add, everyone};
use blackbox::tool::{self, Machine, Run};
use blackbox::{DOMAIN, Response, User};
use serde_json::{Value, json};

/// Dana: the Builder, in the `devops` Group.
const DANA: &str = "00u-dana-1903";
/// Hedy: the colleague in `devops` and `staff`, who never wrote the note.
const HEDY: &str = "00u-hedy-1914";
/// Mallory: in `staff` (so the Application is shared) but not `devops`.
const MALLORY: &str = "00u-mallory-1910";
const STAFF: &str = "staff";
const DESCRIPTION: &str = "Incidents of the DevOps team";
const OWNER: &str = "The DevOps team";
const CONTACT: &str = "Dana Ops, #devops-access on chat";
const READ_PASSWORD: &str = "VIBE_RESOURCE_READ_PASSWORD";

fn people() -> Vec<Person> {
    vec![
        sessions::ada_administrator(),
        Person::new(DANA)
            .named("Dana Ops")
            .email("dana@example.test")
            .in_groups(&[reference::RESOURCE]),
        Person::new(sessions::GRACE)
            .named("Grace Hopper")
            .email("grace@example.test")
            .in_groups(&[reference::RESOURCE, STAFF]),
        Person::new(HEDY)
            .named("Hedy Lamarr")
            .email("hedy@example.test")
            .in_groups(&[reference::RESOURCE, STAFF]),
        Person::new(MALLORY)
            .named("Mallory Intruder")
            .email("mallory@example.test")
            .in_groups(&[STAFF]),
    ]
}

fn has_group(value: &Value, group: &str) -> bool {
    value
        .as_array()
        .is_some_and(|groups| groups.iter().any(|g| g.as_str() == Some(group)))
}

fn record_response_request(field: &mut String, value: String) {
    assert!(
        !value.is_empty(),
        "expected a request id from the actual response"
    );
    *field = value;
}

fn incident_ids(incidents: &[Value]) -> Vec<u64> {
    incidents
        .iter()
        .map(|incident| {
            incident["id"].as_u64().unwrap_or_else(|| {
                panic!("expected each incident to have a positive numeric id, got {incident}")
            })
        })
        .collect()
}

fn incident_of(incidents: &[Value], id: u64) -> &Value {
    incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(id))
        .unwrap_or_else(|| panic!("expected incident {id} in {incidents:?}"))
}

fn notes_of(incident: &Value) -> Vec<Value> {
    incident["notes"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("expected incident {incident} to have `notes` as an array"))
}

/// Finds sensitive marker occurrences in `text`, naming only what kind and
/// where; never includes the marker's value.
fn find_sensitive_in(
    markers: &[(String, String)],
    port: u16,
    whence: &str,
    text: &str,
) -> Vec<String> {
    let mut found = Vec::new();
    for (what, value) in markers {
        if !value.is_empty() && text.contains(value.as_str()) {
            found.push(format!("{what} in {whence}"));
        }
    }
    if shared_database::find_port(text, port) {
        found.push(format!("the shared database's port in {whence}"));
    }
    found
}

/// Fails unless none of `markers` (or the shared database's port) occurs in
/// any of `texts`. Failure messages name only what kind and where, never a
/// marker value or the text that held it.
fn assert_no_sensitive_values(
    markers: &[(String, String)],
    port: u16,
    texts: &[(String, String)],
    context: &str,
) {
    let found: Vec<String> = texts
        .iter()
        .flat_map(|(whence, text)| find_sensitive_in(markers, port, whence, text))
        .collect();
    assert!(
        found.is_empty(),
        "{context}: expected no credential, role, database name, host or port in diagnostics, but found: {}",
        found.join("; ")
    );
}

/// The kind of one allowed Operation log entry of the walk's known gateway
/// path. Exact multisets of these kinds are compared per request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LogKind {
    SharedQuery,
    OwnQuery,
    OwnExecute,
    History,
}

/// Everything the walk has learned and observed, so that the later steps can
/// match the earlier actual responses and refusal evidence.
struct Walk {
    at: Installation,
    db: SharedDatabase,
    ada_machine: Machine,
    dana_machine: Machine,
    hedy_machine: Machine,
    project: TempProject,
    setup: Option<SetupCredential>,
    ada_tool: Option<String>,
    dana_tool: Option<String>,
    hedy_tool: Option<String>,
    /// Every command output and checked answer, labelled, for the audit that
    /// no credential leaked into diagnostics.
    diagnostics: Vec<(String, String)>,
    fingerprint: String,
    local_note_body: String,
    local_incident_ids: Vec<u64>,
    local_incident_titles: Vec<String>,
    shared_original: String,
    shared_updated: String,
    shared_note_id: u64,
    dana_deploy_check_request: String,
    grace_initial_request: String,
    grace_create_request: String,
    grace_update_request: String,
    grace_final_request: String,
    grace_history_request: String,
    hedy_open_request: String,
    mallory_refused_request: String,
    probe_whoami_request: String,
    probe_refused_request: String,
    probe_marker: String,
    forger_allowed_request: String,
    forger_refused_request: String,
    forger_allowed_marker: String,
    forger_refused_marker: String,
}

impl Walk {
    fn start() -> Self {
        let provider = Provider::start(&people());
        let at = Installation::unconnected(provider, &oidc_options());
        let db = SharedDatabase::create();
        Self {
            at,
            db,
            ada_machine: Machine::new(),
            dana_machine: Machine::new(),
            hedy_machine: Machine::new(),
            project: TempProject::new("eight-step-walk"),
            setup: None,
            ada_tool: None,
            dana_tool: None,
            hedy_tool: None,
            diagnostics: Vec::new(),
            fingerprint: String::new(),
            local_note_body: format!("local-evidence-{}", shared_database::token()),
            local_incident_ids: Vec::new(),
            local_incident_titles: Vec::new(),
            shared_original: format!("shared-before-edit-{}", shared_database::token()),
            shared_updated: format!("shared-after-edit-{}", shared_database::token()),
            shared_note_id: 0,
            dana_deploy_check_request: String::new(),
            grace_initial_request: String::new(),
            grace_create_request: String::new(),
            grace_update_request: String::new(),
            grace_final_request: String::new(),
            grace_history_request: String::new(),
            hedy_open_request: String::new(),
            mallory_refused_request: String::new(),
            probe_whoami_request: String::new(),
            probe_refused_request: String::new(),
            probe_marker: format!("undeclared-probe-{}", shared_database::token()),
            forger_allowed_request: String::new(),
            forger_refused_request: String::new(),
            forger_allowed_marker: format!("forger-allowed-{}", shared_database::token()),
            forger_refused_marker: format!("forger-refused-{}", shared_database::token()),
        }
    }

    /// Credentials and connection values that must not appear in diagnostics,
    /// project files, machines or the program's log, labelled and never
    /// printed.
    fn sensitive_markers(&self) -> Vec<(String, String)> {
        let mut markers = vec![(
            "the OIDC client secret".to_owned(),
            self.at.provider.client_secret().expose().to_owned(),
        )];
        if let Some(setup) = &self.setup {
            markers.push(("the setup credential".to_owned(), setup.expose().to_owned()));
        }
        if let Some(key) = self.at.key() {
            markers.push(("the installation key".to_owned(), key.expose().to_owned()));
        }
        markers.extend(blackbox::resources::secrets_of(
            &self.db,
            &[&self.db.reader],
        ));
        markers
    }

    fn assert_no_sensitive_in(&self, texts: &[(String, String)], context: &str) {
        assert_no_sensitive_values(&self.sensitive_markers(), self.db.port(), texts, context);
    }

    fn assert_no_sensitive_in_machine(&self, machine: &Machine, context: &str) {
        let mut found = Vec::new();
        for (what, value) in self.sensitive_markers() {
            if value.is_empty() {
                continue;
            }
            let files = machine.files_holding(&value);
            if !files.is_empty() {
                found.push(format!("{what} on the machine in {files:?}"));
            }
        }
        assert!(
            found.is_empty(),
            "{context}: expected no credential, role, database name or host kept on the machine, but found: {}",
            found.join("; ")
        );
    }

    fn assert_no_sensitive_in_project(&self, context: &str) {
        let mut found = Vec::new();
        for (what, value) in self.sensitive_markers() {
            if value.is_empty() {
                continue;
            }
            let files = local::files_holding(&self.project.dir, value.as_bytes());
            if !files.is_empty() {
                found.push(format!("{what} in {files:?}"));
            }
        }
        assert!(
            found.is_empty(),
            "{context}: expected no credential, role, database name or host in project files, but found: {}",
            found.join("; ")
        );
    }

    fn keep_run(&mut self, run: &Run, context: &str) {
        let texts = vec![
            (format!("{context} standard output"), run.stdout.clone()),
            (format!("{context} standard error"), run.stderr.clone()),
        ];
        self.assert_no_sensitive_in(&texts, context);
        self.diagnostics.extend(texts);
    }

    fn keep_text(&mut self, label: &str, text: &str, context: &str) {
        let texts = vec![(label.to_owned(), text.to_owned())];
        self.assert_no_sensitive_in(&texts, context);
        self.diagnostics.extend(texts);
    }

    fn keep_response(&mut self, response: &Response, context: &str) {
        let texts = vec![(context.to_owned(), response.text())];
        self.assert_no_sensitive_in(&texts, context);
        self.diagnostics.extend(texts);
    }

    fn local_request(
        &mut self,
        local: &local::Local,
        path: &str,
        user: &str,
        extra: &[&str],
        context: &str,
    ) -> Requested {
        let dir = self.project.dir.clone();
        let run = local.request(&dir, path, user, extra);
        self.keep_run(&run, context);
        Requested::of(&run)
    }

    /// Fails unless `incidents` are the deployed shared database's two open
    /// incidents (`1` and `3`) with no local test row or note marker in them.
    fn assert_deployed_incidents(&self, incidents: &[Value], context: &str) {
        let ids = incident_ids(incidents);
        assert_eq!(
            ids,
            [1, 3],
            "{context}: expected the shared database's open incidents 1 and 3 only, got {incidents:?}"
        );
        let first = incident_of(incidents, 1);
        let third = incident_of(incidents, 3);
        assert_eq!(
            first["title"],
            json!("Disk full on db-7"),
            "{context}: expected incident 1's title, got {first}"
        );
        assert_eq!(
            third["title"],
            json!(self.db.row_marker),
            "{context}: expected incident 3's title, got {third}"
        );
        let text = serde_json::to_string(incidents).unwrap_or_default();
        for hidden in ["Login page slow", self.local_note_body.as_str()] {
            assert!(
                !text.contains(hidden),
                "{context}: expected closed incident or local note {hidden:?} absent, got {text}"
            );
        }
        for id in &self.local_incident_ids {
            assert!(
                !ids.contains(id),
                "{context}: expected no local incident id {id} in deployed incidents, got {incidents:?}"
            );
        }
        for title in &self.local_incident_titles {
            assert!(
                !text.contains(title.as_str()),
                "{context}: expected no local incident title {title:?} in deployed incidents, got {text}"
            );
        }
    }

    fn assert_no_notes(&self, incidents: &[Value], context: &str) {
        self.assert_deployed_incidents(incidents, context);
        for incident in incidents {
            let notes = notes_of(incident);
            assert!(
                notes.is_empty(),
                "{context}: expected no notes on deployed incidents, got {incident}"
            );
        }
    }

    fn assert_note_on_incident_one(
        &self,
        incidents: &[Value],
        note_id: u64,
        body: &str,
        context: &str,
    ) {
        self.assert_deployed_incidents(incidents, context);
        let first = incident_of(incidents, 1);
        let third = incident_of(incidents, 3);
        assert_eq!(
            notes_of(first),
            vec![json!({ "id": note_id, "body": body })],
            "{context}: expected the note on incident 1 only, got {first}"
        );
        assert!(
            notes_of(third).is_empty(),
            "{context}: expected incident 3 without a note, got {third}"
        );
    }

    fn step_1_observe_unconnected(&mut self) {
        let answer = connection::installation_of(&self.at.vm);
        self.keep_response(&answer, "GET /v1/installation before OIDC is connected");
        reference::assert_http_json_response(&answer, 200, "GET /v1/installation");
        assert_eq!(
            answer.json(),
            json!({ "domain": DOMAIN, "sign_in": "none", "sign_in_address": null }),
            "expected the installation to say sign-in is unconnected"
        );
    }

    fn step_2_setup_connects_oidc_and_registers(&mut self) {
        let connection = Connection::to(&self.at.provider);
        let setup = connection::setup_credential(self.at.vm.platform());
        self.setup = Some(setup.clone());
        let run = connection::connect_with_setup(
            &self.ada_machine,
            &self.at.vm,
            &setup,
            &connection,
            true,
        );
        self.keep_run(&run, "vibe admin connect-oidc with the setup credential");
        let printed = run.ok_json();
        assert_eq!(
            printed["issuer"],
            json!(connection.issuer),
            "expected the connected issuer, got {printed}"
        );
        assert_eq!(
            printed["client_id"],
            json!(connection.client_id),
            "expected the connected client id, got {printed}"
        );
        assert_eq!(
            printed["connected_by"],
            json!("setup-credential"),
            "expected the connection made with the setup credential, got {printed}"
        );
        assert!(
            blackbox::administrators::keys(&printed["administrators"])
                .contains(&format!("group:{}", scenario::ADMINISTRATORS)),
            "expected the administrators' Group on the connection, got {printed}"
        );

        let after = connection::installation_of(&self.at.vm);
        self.keep_response(&after, "GET /v1/installation after OIDC is connected");
        reference::assert_http_json_response(&after, 200, "GET /v1/installation after connect");
        assert_eq!(
            after.json(),
            json!({
                "domain": DOMAIN,
                "sign_in": "oidc",
                "sign_in_address": self.at.auth_origin(),
            }),
            "expected the installation to say OIDC is connected"
        );

        let signed_in = self.at.sign_in_tool(&self.ada_machine, sessions::ADA);
        assert_eq!(signed_in["user"], json!(sessions::ADA), "{signed_in}");
        assert!(
            has_group(&signed_in["groups"], scenario::ADMINISTRATORS),
            "expected Ada in the administrators' Group, got {signed_in}"
        );
        assert_eq!(
            signed_in["platform_administrator"],
            json!(true),
            "{signed_in}"
        );
        self.keep_text(
            "vibe sign-in as Ada",
            &signed_in.to_string(),
            "Ada's sign-in output",
        );
        let credential = self.ada_machine.kept_credential(&self.at.vm);
        self.ada_tool = Some(credential);
        assert_eq!(
            self.ada_machine.credential_files().len(),
            1,
            "expected Ada's machine to keep one credential file"
        );

        let run = self.ada_machine.run(&["whoami", "--json"]);
        self.keep_run(&run, "vibe whoami as Ada");
        let who = run.ok_json();
        assert_eq!(who["user"], json!(sessions::ADA), "{who}");
        assert_eq!(who["platform_administrator"], json!(true), "{who}");
        assert!(
            has_group(&who["groups"], scenario::ADMINISTRATORS),
            "expected Ada's whoami to name the administrators' Group, got {who}"
        );

        let host = self.db.host();
        let port = self.db.port().to_string();
        let database = self.db.name().to_owned();
        let role = self.db.reader.role.clone();
        let password = self.db.reader.password().to_owned();
        let env = [(READ_PASSWORD, password.as_str())];
        let run = self.ada_machine.run_with_env(
            &[
                "admin",
                "resource",
                "register",
                reference::RESOURCE,
                "--kind",
                "postgres",
                "--description",
                DESCRIPTION,
                "--owner",
                OWNER,
                "--contact",
                CONTACT,
                "--host",
                host.as_str(),
                "--port",
                port.as_str(),
                "--database",
                database.as_str(),
                "--read-role",
                role.as_str(),
                "--json",
            ],
            &env,
        );
        self.keep_run(&run, "vibe admin resource register devops");
        let registered = run.ok_json();
        assert_eq!(
            registered["name"],
            json!(reference::RESOURCE),
            "{registered}"
        );
        assert_eq!(registered["kind"], json!("postgres"), "{registered}");
        assert_eq!(
            registered["description"],
            json!(DESCRIPTION),
            "{registered}"
        );
        assert_eq!(registered["owner"], json!(OWNER), "{registered}");
        assert_eq!(registered["contact"], json!(CONTACT), "{registered}");
        assert_eq!(
            registered["created_by"],
            json!(sessions::ADA),
            "{registered}"
        );
        assert_eq!(registered["warnings"], json!([]), "{registered}");

        let run = self.ada_machine.run(&[
            "admin",
            "grant",
            reference::RESOURCE,
            "--group",
            reference::RESOURCE,
            "--access",
            "read",
            "--json",
        ]);
        self.keep_run(&run, "vibe admin grant devops --group devops --access read");
        let granted = run.ok_json();
        assert_eq!(granted["resource"], json!(reference::RESOURCE), "{granted}");
        assert_eq!(granted["group"], json!(reference::RESOURCE), "{granted}");
        assert_eq!(granted["source"], json!("directory"), "{granted}");
        assert_eq!(granted["access"], json!("read"), "{granted}");
        assert_eq!(granted["changed"], json!(true), "{granted}");
        assert!(granted["was"].is_null(), "{granted}");

        let run = self
            .ada_machine
            .run(&["admin", "resources", reference::RESOURCE, "--json"]);
        self.keep_run(&run, "vibe admin resources devops");
        let view = run.ok_json();
        assert_eq!(
            keys_of(&view),
            [
                "contact",
                "created_at",
                "created_by",
                "description",
                "grants",
                "grants_more",
                "kind",
                "location",
                "logins",
                "name",
                "owner",
                "problem",
                "usable",
            ],
            "expected the Resource as an administrator reads it, got {view}"
        );
        assert_eq!(view["name"], json!(reference::RESOURCE), "{view}");
        assert_eq!(view["kind"], json!("postgres"), "{view}");
        assert_eq!(view["description"], json!(DESCRIPTION), "{view}");
        assert_eq!(view["owner"], json!(OWNER), "{view}");
        assert_eq!(view["contact"], json!(CONTACT), "{view}");
        assert_eq!(view["created_by"], json!(sessions::ADA), "{view}");
        blackbox::api::assert_recent_rfc3339(&view["created_at"], 300, "the Resource's created_at");
        assert_eq!(view["usable"], json!(true), "{view}");
        assert!(view["problem"].is_null(), "{view}");
        assert_eq!(
            view["logins"],
            json!({ "read": true, "write": false, "structure": false }),
            "{view}"
        );
        assert!(view["location"].is_null(), "{view}");
        assert_eq!(view["grants_more"], json!(0), "{view}");
        let grants = view["grants"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `grants` an array, got {view}"));
        assert_eq!(grants.len(), 1, "{view}");
        let grant = &grants[0];
        assert_eq!(grant["group"], json!(reference::RESOURCE), "{grant}");
        assert_eq!(grant["source"], json!("directory"), "{grant}");
        assert_eq!(grant["access"], json!("read"), "{grant}");
        assert_eq!(grant["granted_by"], json!(sessions::ADA), "{grant}");
        assert!(grant["granted_at"].is_string(), "{grant}");
        blackbox::api::assert_recent_rfc3339(&grant["granted_at"], 300, "the Grant's granted_at");

        let run = self.ada_machine.run(&[
            "admin",
            "grants",
            "--resource",
            reference::RESOURCE,
            "--json",
        ]);
        self.keep_run(&run, "vibe admin grants --resource devops");
        let listed = run.ok_json();
        assert_eq!(
            blackbox::resources::member_names(&listed),
            ["grants", "grants_more"],
            "expected the Grants listing, got {listed}"
        );
        assert_eq!(listed["grants_more"], json!(0), "{listed}");
        assert_eq!(
            blackbox::resources::without_who_and_when(&listed["grants"]),
            json!([{ "group": reference::RESOURCE, "access": "read" }]),
            "expected the read Grant for Group devops, got {listed}"
        );
        let entry = &listed["grants"][0];
        assert_eq!(entry["granted_by"], json!(sessions::ADA), "{entry}");
        blackbox::api::assert_recent_rfc3339(&entry["granted_at"], 300, "the listed Grant");

        // Credentials out of diagnostics and the platform database's clear
        // columns in step 2.
        let texts = self.diagnostics.clone();
        self.assert_no_sensitive_in(&texts, "step 2 diagnostics");
        self.assert_no_sensitive_in_machine(&self.ada_machine, "step 2 Ada's machine");
        let mut platform_secrets: Vec<(String, String)> = self
            .sensitive_markers()
            .into_iter()
            .filter(|(what, _)| {
                what == "the setup credential"
                    || what == "the OIDC client secret"
                    || what == "the installation key"
                    || what == "a password"
            })
            .collect();
        if let Some(credential) = &self.ada_tool {
            platform_secrets.push(("Ada's tool credential".to_owned(), credential.clone()));
        }
        for (what, value) in platform_secrets {
            let holding = tool::platform_tables_holding(self.at.vm.platform(), &value);
            assert!(
                holding.is_empty(),
                "step 2: expected the platform database not to hold {what} in clear, but these tables hold it: {holding:?}"
            );
        }
        let mut log_secrets: Vec<String> = self
            .sensitive_markers()
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        if let Some(credential) = &self.ada_tool {
            log_secrets.push(credential.clone());
        }
        log_secrets.extend(self.at.provider.issued());
        self.at
            .assert_none_in_log(&log_secrets, "step 2 credentials");
    }

    fn step_3_builder_creates_pulls_generates_and_checks(&mut self) {
        let signed_in = self.at.sign_in_tool(&self.dana_machine, DANA);
        assert_eq!(signed_in["user"], json!(DANA), "{signed_in}");
        assert!(
            has_group(&signed_in["groups"], reference::RESOURCE),
            "expected Dana in Group devops, got {signed_in}"
        );
        assert_eq!(
            signed_in["platform_administrator"],
            json!(false),
            "{signed_in}"
        );
        self.keep_text(
            "vibe sign-in as Dana",
            &signed_in.to_string(),
            "Dana's sign-in output",
        );
        let credential = self.dana_machine.kept_credential(&self.at.vm);
        self.dana_tool = Some(credential);
        assert_eq!(
            self.dana_machine.credential_files().len(),
            1,
            "expected Dana's machine to keep one credential file"
        );

        let run = self.dana_machine.run(&["whoami", "--json"]);
        self.keep_run(&run, "vibe whoami as Dana");
        let who = run.ok_json();
        assert_eq!(who["user"], json!(DANA), "{who}");
        assert!(
            has_group(&who["groups"], reference::RESOURCE),
            "expected Dana's whoami to name devops, got {who}"
        );

        let run = self.dana_machine.run(&["resources", "--json"]);
        self.keep_run(&run, "vibe resources as Dana");
        let listed = run.ok_json();
        let resources = listed["resources"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `resources` an array, got {listed}"));
        assert_eq!(
            resources.len(),
            1,
            "expected only devops registered, got {listed}"
        );
        let devops = &resources[0];
        assert_eq!(
            keys_of(devops),
            [
                "contact",
                "description",
                "kind",
                "name",
                "owner",
                "your_access",
            ],
            "expected the Resource listing shape, got {devops}"
        );
        assert_eq!(devops["name"], json!(reference::RESOURCE), "{devops}");
        assert_eq!(devops["kind"], json!("postgres"), "{devops}");
        assert_eq!(devops["description"], json!(DESCRIPTION), "{devops}");
        assert_eq!(devops["owner"], json!(OWNER), "{devops}");
        assert_eq!(devops["contact"], json!(CONTACT), "{devops}");
        assert_eq!(devops["your_access"], json!("read"), "{devops}");

        let created = project::new_project(
            &self.dana_machine,
            reference::APPLICATION,
            &self.project.dir,
        );
        assert_eq!(created["name"], json!(reference::APPLICATION), "{created}");
        assert!(
            created["files"]
                .as_array()
                .is_some_and(|files| files.iter().any(|f| f.as_str() == Some("manifest.ts"))),
            "expected the real `vibe new` template, got {created}"
        );
        self.keep_text(
            "vibe new incident-board",
            &created.to_string(),
            "the new project's output",
        );
        assert_eq!(
            Tree::of(&self.project.dir).files(),
            project::template_files(),
            "expected the real template's files before the reference sources are added"
        );

        reference::copy_reference_sources(&self.project.dir);
        for relative in reference::reference_source_files() {
            assert!(
                self.project.path(&relative).is_file(),
                "expected reference source {relative} copied into the template project"
            );
        }
        for generated in [reference::PULLED_SCHEMA, reference::MIGRATION_SQL] {
            assert!(
                !self.project.path(generated).exists(),
                "expected {generated} to be written by the real commands, not copied"
            );
        }

        let dir = self.project.dir.to_str().unwrap_or_else(|| {
            panic!(
                "expected the project directory as UTF-8: {:?}",
                self.project.dir
            )
        });
        let run = self
            .dana_machine
            .run(&["pull", reference::RESOURCE, "--project", dir, "--json"]);
        self.keep_run(&run, "vibe pull devops");
        let pulled = run.ok_json();
        assert_eq!(pulled["resource"], json!(reference::RESOURCE), "{pulled}");
        assert_eq!(pulled["your_access"], json!("read"), "{pulled}");
        blackbox::structure::assert_fingerprint(&pulled["fingerprint"], "the pull of devops");
        self.fingerprint = pulled["fingerprint"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let files = pulled["files"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `files` an array, got {pulled}"));
        assert_eq!(files.len(), 3, "{pulled}");
        assert!(
            files.iter().all(|file| file["changed"] == json!(true)),
            "expected all three pulled files written, got {pulled}"
        );
        assert_eq!(
            pulled["test_users"],
            json!({
                "file": reference::DEV_JSON,
                "changed": true,
                "grant": { "group": "builder", "resource": reference::RESOURCE, "access": "read" },
            }),
            "expected the Builder's read Grant copied into vibe.dev.json, got {pulled}"
        );
        reference::assert_reference_dev_users(&self.project.dir);
        reference::assert_pulled_matches_fixture(&self.project.dir);

        let run = generate::generate(
            &self.dana_machine,
            &self.project.dir,
            &["--name", reference::MIGRATION_NAME],
        );
        self.keep_run(&run, "vibe generate --name notes");
        let made = Generated::made(&run, &self.project.dir);
        assert_eq!(made.name, reference::MIGRATION_TAG);
        assert_eq!(made.file, reference::MIGRATION_SQL);
        reference::assert_generated_migration_matches_fixture(&self.project.dir);

        let before_check = Tree::of(&self.project.dir);
        let run = project::check(&self.dana_machine, &self.project.dir);
        self.keep_run(&run, "vibe check");
        let report = Report::clean(&run);
        assert_eq!(report.body["ok"], json!(true), "{}", run.describe());
        assert_eq!(
            before_check.differences(&Tree::of(&self.project.dir)),
            Vec::<String>::new(),
            "expected `vibe check` to write nothing in the project"
        );

        self.assert_no_sensitive_in_project("step 3 after pull, generate and check");
        self.assert_no_sensitive_in_machine(&self.ada_machine, "step 3 Ada's machine");
        self.assert_no_sensitive_in_machine(&self.dana_machine, "step 3 Dana's machine");
    }

    fn step_4_local_stand_in_run_preserves_local_note(&mut self) {
        let local = local::Local::new();
        let dir = self.project.dir.clone();
        let run = local.request(&dir, "/incidents", BUILDER, &[]);
        self.keep_run(&run, "vibe request /incidents as builder");
        let listed = Requested::of(&run);
        reference::assert_json_response(&listed, 200, "local GET /incidents as builder");
        let body = listed.json();
        let incidents = reference::assert_incidents_body(&body, "local GET /incidents as builder");
        assert!(
            !incidents.is_empty(),
            "expected the granted local test User to see local open incidents, got {body}"
        );
        let text = body.to_string();
        for shared in [
            "Disk full on db-7",
            self.db.row_marker.as_str(),
            "Login page slow",
        ] {
            assert!(
                !text.contains(shared),
                "expected local test rows distinct from the shared database's row {shared:?}, got {text}"
            );
        }
        let loaded = listed.test_rows();
        let loaded = loaded
            .as_array()
            .unwrap_or_else(|| panic!("expected `test_rows` an array, got {loaded}"));
        for file in [reference::SHARED_ROWS, reference::OWN_ROWS] {
            let rows = loaded
                .iter()
                .find(|row| row["file"].as_str() == Some(file))
                .unwrap_or_else(|| panic!("expected the local run to load {file}, got {loaded:?}"));
            assert!(
                rows["rows"].as_u64().is_some_and(|n| n > 0),
                "expected {file} to load rows, got {rows}"
            );
        }
        self.local_incident_ids = incidents
            .iter()
            .map(|incident| incident["id"].as_u64().unwrap_or_default())
            .collect();
        self.local_incident_titles = incidents
            .iter()
            .map(|incident| incident["title"].as_str().unwrap_or_default().to_owned())
            .collect();
        let target_id = incidents
            .iter()
            .find(|incident| notes_of(incident).is_empty())
            .or_else(|| incidents.first())
            .and_then(|incident| incident["id"].as_u64())
            .unwrap_or_else(|| panic!("expected a local open incident id, got {body}"));
        let target_notes_before = notes_of(incident_of(incidents, target_id)).len();

        let note_body = self.local_note_body.clone();
        let post_body = json!({ "incidentId": target_id, "body": note_body }).to_string();
        let wrote = self.local_request(
            &local,
            "/notes",
            BUILDER,
            &[
                "--method",
                "POST",
                "--header",
                "content-type: application/json",
                "--data",
                post_body.as_str(),
            ],
            "vibe request POST /notes as builder",
        );
        reference::assert_json_response(&wrote, 201, "local POST /notes as builder");
        let note_id = reference::assert_returned_note(
            &wrote.json(),
            &note_body,
            "local POST /notes as builder",
        );
        let operations = wrote.operations();
        assert!(
            operations.iter().any(|entry| {
                entry["resource"].as_str() == Some(reference::RESOURCE)
                    && entry["outcome"].as_str() == Some("allowed")
                    && entry["operation"].as_str() == Some("query")
            }),
            "expected the builder's allowed devops read in the local Operation log, got {operations:?}"
        );
        assert!(
            operations.iter().any(|entry| {
                entry["own_database"] == json!(true)
                    && entry["actor"].as_str() == Some("user")
                    && entry["operation"].as_str() == Some("execute")
                    && entry["outcome"].as_str() == Some("allowed")
            }),
            "expected the builder's own write in the local Operation log, got {operations:?}"
        );

        let run = local.request(&dir, "/incidents", BUILDER, &[]);
        self.keep_run(&run, "vibe request /incidents as builder after the note");
        let after = Requested::of(&run);
        reference::assert_json_response(&after, 200, "local GET /incidents after the note");
        let after_body = after.json();
        let after_incidents =
            reference::assert_incidents_body(&after_body, "local GET /incidents after the note");
        let target_notes = notes_of(incident_of(after_incidents, target_id));
        assert!(
            target_notes
                .iter()
                .any(|note| note["id"] == json!(note_id) && note["body"] == json!(note_body)),
            "expected the distinct local note on incident {target_id}, got {after_body}"
        );
        assert_eq!(
            target_notes.len(),
            target_notes_before + 1,
            "expected the local note added to incident {target_id} without changing its earlier notes, got {after_body}"
        );
        for incident in after_incidents {
            if incident["id"].as_u64() != Some(target_id) {
                assert!(
                    notes_of(incident)
                        .iter()
                        .all(|note| note["body"] != json!(note_body)),
                    "expected the local note only on incident {target_id}, got {after_body}"
                );
            }
        }

        let change_run = local.change_history(&dir, &[]);
        self.keep_run(&change_run, "vibe local change-history");
        let changes = change_run.ok_json();
        let changes = changes["changes"].as_array().cloned().unwrap_or_else(|| {
            panic!("expected `changes` an array, got {}", change_run.describe())
        });
        assert!(
            changes.iter().any(|change| {
                change["kind"] == json!("insert")
                    && change["new"]["body"] == json!(note_body)
                    && change["user_id"] == json!(BUILDER)
                    && change["actor"] == json!("user")
                    && change["request"] == json!(wrote.request_id())
            }),
            "expected the local note in the local Change history under builder's request {}, got {changes:?}",
            wrote.request_id()
        );

        let refused = self.local_request(
            &local,
            "/incidents",
            OUTSIDER,
            &[],
            "vibe request /incidents as outsider",
        );
        reference::assert_no_grant(
            refused.status(),
            &refused.json(),
            OUTSIDER,
            "local GET /incidents as outsider",
        );
        let refused_text = refused.text();
        for hidden in [
            note_body.as_str(),
            "Disk full on db-7",
            self.db.row_marker.as_str(),
        ] {
            assert!(
                !refused_text.contains(hidden),
                "expected the outsider's refusal to disclose nothing (found {hidden:?})"
            );
        }
        for title in &self.local_incident_titles {
            assert!(
                !refused_text.contains(title.as_str()),
                "expected the outsider's refusal not to disclose local incident {title:?}"
            );
        }
    }

    fn step_5_commit_deploy_and_verify_first_version(&mut self) {
        let dir = self.project.dir.clone();
        deploy::init_repository(&dir);
        let commit = deploy::commit_all(&dir, "The incident board");
        assert_eq!(
            deploy::status(&dir).trim(),
            "",
            "expected a clean working tree after committing the project"
        );
        let tracked = deploy::git_ok(&dir, &["ls-files"]);
        assert!(
            tracked.lines().all(|path| !path.starts_with(".vibe/local")),
            "expected the local stand-in state not committed, got:\n{tracked}"
        );
        self.assert_no_sensitive_in_project("step 5 before commit");

        let before_deploy = deploy::project_tree(&dir);
        let run = deploy::deploy(&self.dana_machine, &dir, &[]);
        self.keep_run(&run, "vibe deploy");
        let deployed = Deployed::of(&run);
        assert_eq!(deployed.application, reference::APPLICATION);
        assert_eq!(
            deployed.body["address"],
            json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
            "expected the Application address, got {}",
            run.describe()
        );
        assert!(
            deployed.created,
            "expected the first deploy to create the Application"
        );
        assert_eq!(deployed.version, 1);
        assert_eq!(deployed.git_commit, commit);
        assert_eq!(
            deployed.migrations_applied,
            vec![reference::MIGRATION_TAG.to_owned()],
            "expected the generated own migration applied, got {}",
            run.describe()
        );
        assert_eq!(
            deployed.structures,
            json!({ reference::RESOURCE: self.fingerprint }),
            "expected the pulled structure's fingerprint recorded, got {}",
            run.describe()
        );
        assert_eq!(
            deployed.pulled_of(reference::RESOURCE),
            json!({ "resource": reference::RESOURCE, "changed": false, "files": [] }),
            "expected the unchanged structure pulled again with no file written, got {}",
            run.describe()
        );
        assert_eq!(
            sharing::keys(&json!(deployed.contributors)),
            vec![format!("user:{DANA}")],
            "expected Dana as the Contributor, got {}",
            run.describe()
        );
        assert!(
            deployed.shared_with.is_empty(),
            "expected the new Application shared with nobody, got {}",
            run.describe()
        );
        assert!(
            deployed.warnings.is_empty() && deployed.notes.is_empty(),
            "expected no warnings or notes from the deploy, got {}",
            run.describe()
        );
        assert!(deployed.body["disabled"].is_null(), "{}", run.describe());
        assert_eq!(
            before_deploy.differences(&deploy::project_tree(&dir)),
            Vec::<String>::new(),
            "expected an unchanged structure's deploy to write nothing in the project"
        );

        let run = self
            .dana_machine
            .run(&["versions", reference::APPLICATION, "--json"]);
        self.keep_run(&run, "vibe versions incident-board");
        let versions = run.ok_json();
        assert_eq!(
            keys_of(&versions),
            [
                "address",
                "application",
                "latest_version",
                "serving_version",
                "versions",
            ],
            "expected the Versions listing shape, got {versions}"
        );
        assert_eq!(
            versions["application"],
            json!(reference::APPLICATION),
            "{versions}"
        );
        assert_eq!(
            versions["address"],
            json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
            "{versions}"
        );
        assert_eq!(versions["serving_version"], json!(1), "{versions}");
        assert_eq!(versions["latest_version"], json!(1), "{versions}");
        let listed = versions["versions"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `versions` an array, got {versions}"));
        assert_eq!(listed.len(), 1, "{versions}");
        let one = &listed[0];
        assert_eq!(one["number"], json!(1), "{one}");
        assert_eq!(one["git_commit"], json!(commit), "{one}");
        assert_eq!(one["deployed_by"], json!(DANA), "{one}");
        assert_eq!(one["serving"], json!(true), "{one}");
        assert!(one["deployed_at"].is_string(), "{one}");

        // The deployed address serves Version 1, and the deployed own database
        // has no local note or local test row.
        let mut dana_browser = self.at.browser_as(DANA);
        let steps = self
            .at
            .sign_in(&mut dana_browser, reference::APPLICATION, "/incidents");
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(
            &last.response,
            "Dana's GET /incidents on the first serving Version",
        );
        let incidents = reference::assert_http_incidents(
            &last.response,
            200,
            "Dana's GET /incidents on the first serving Version",
        );
        self.assert_no_notes(&incidents, "the deployed database after the first deploy");
        let records = self.at.vm.records_of(&last.response);
        assert_eq!(
            records.request["application"],
            json!(reference::APPLICATION)
        );
        assert_eq!(records.request["user"], json!(DANA));
        assert_eq!(records.request["version"], json!(1));
        records.assert_host_saw_only(DANA, reference::APPLICATION);
        record_response_request(
            &mut self.dana_deploy_check_request,
            last.response.request_id(),
        );

        let run = sharing::tool_json(
            &self.dana_machine,
            &["share", reference::APPLICATION, "--group", STAFF],
        );
        self.keep_run(&run, "vibe share incident-board --group staff");
        let shared = sharing::assert_change_printed(&run, reference::APPLICATION);
        assert_eq!(
            sharing::keys(&shared["added"]),
            vec![format!("group:{STAFF}")],
            "expected Group staff added to sharing, got {shared}"
        );
        assert_eq!(shared["removed"], json!([]), "{shared}");
        assert_eq!(
            sharing::keys(&shared["visible_to"]["contributors"]),
            vec![format!("user:{DANA}")],
            "{shared}"
        );
        assert_eq!(
            sharing::keys(&shared["visible_to"]["shared_with"]),
            vec![format!("group:{STAFF}")],
            "{shared}"
        );
        self.assert_no_sensitive_in_project("step 5 after commit and deploy");
        self.assert_no_sensitive_in_machine(&self.dana_machine, "step 5 Dana's machine");
    }

    fn step_6_grace_writes_edits_and_reads_history(&mut self) {
        let mut grace_browser = self.at.browser_as(sessions::GRACE);
        let steps = self
            .at
            .sign_in(&mut grace_browser, reference::APPLICATION, "/incidents");
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(&last.response, "Grace's GET /incidents before writing");
        let incidents = reference::assert_http_incidents(
            &last.response,
            200,
            "Grace's GET /incidents before writing",
        );
        self.assert_no_notes(&incidents, "Grace's first read before any note");
        record_response_request(&mut self.grace_initial_request, last.response.request_id());

        let page = self.at.app_url(reference::APPLICATION, "/incidents");
        let notes_url = self.at.app_url(reference::APPLICATION, "/notes");
        let original = self.shared_original.clone();
        let created = grace_browser.fetch_json(
            &page,
            "POST",
            &notes_url,
            &json!({ "incidentId": 1, "body": original }),
        );
        self.keep_response(&created, "Grace's POST /notes");
        reference::assert_http_json_response(&created, 201, "Grace's POST /notes");
        let note_id =
            reference::assert_returned_note(&created.json(), &original, "Grace's POST /notes");
        self.shared_note_id = note_id;
        record_response_request(&mut self.grace_create_request, created.request_id());

        let updated_body = self.shared_updated.clone();
        let update_url = self
            .at
            .app_url(reference::APPLICATION, &format!("/notes/{note_id}"));
        let updated =
            grace_browser.fetch_json(&page, "POST", &update_url, &json!({ "body": updated_body }));
        self.keep_response(&updated, "Grace's POST /notes/<id>");
        reference::assert_http_json_response(&updated, 200, "Grace's POST /notes/<id>");
        let updated_id = reference::assert_returned_note(
            &updated.json(),
            &updated_body,
            "Grace's POST /notes/<id>",
        );
        assert_eq!(updated_id, note_id, "expected the same note updated");
        record_response_request(&mut self.grace_update_request, updated.request_id());

        let after = self
            .at
            .get_json(&mut grace_browser, reference::APPLICATION, "/incidents");
        self.keep_response(&after, "Grace's GET /incidents after editing");
        let after_incidents =
            reference::assert_http_incidents(&after, 200, "Grace's GET /incidents after editing");
        self.assert_note_on_incident_one(
            &after_incidents,
            note_id,
            &updated_body,
            "Grace's read after editing",
        );
        let after_text = serde_json::to_string(&after_incidents).unwrap_or_default();
        assert!(
            !after_text.contains(&original),
            "expected the edited note's old body absent from the later read, got {after_text}"
        );
        record_response_request(&mut self.grace_final_request, after.request_id());

        let history = self.at.get_json(
            &mut grace_browser,
            reference::APPLICATION,
            &format!("/notes/{note_id}/history"),
        );
        self.keep_response(&history, "Grace's GET /notes/<id>/history");
        reference::assert_http_json_response(&history, 200, "Grace's GET /notes/<id>/history");
        reference::assert_note_history_with_requests(
            &history.json(),
            sessions::GRACE,
            &original,
            &updated_body,
            &self.grace_create_request,
            &self.grace_update_request,
            "Grace's note Change history",
        );
        record_response_request(&mut self.grace_history_request, history.request_id());
    }

    fn step_7_hedy_finds_app_on_dashboard_and_with_her_tool(&mut self) {
        let mut hedy_browser = self.at.browser_as(HEDY);
        let (steps, page) = dashboard::oidc_sign_in(&self.at, &mut hedy_browser);
        let last = steps.last().unwrap_or_else(|| panic!("no Dashboard steps"));
        self.keep_response(&last.response, "Hedy's Dashboard after signing in");
        assert_eq!(
            page.user().0,
            HEDY,
            "expected Hedy signed in to the Dashboard, got\n{}",
            describe_steps(&steps)
        );
        let listed = page.listed(reference::APPLICATION);
        assert_eq!(
            listed.relation.as_deref(),
            Some("shared"),
            "expected incident-board found through Group sharing, got {listed:?}\n{}",
            page.describe()
        );
        assert_eq!(listed.serving.as_deref(), Some("1"), "{listed:?}");
        let description = listed
            .description()
            .unwrap_or_else(|| panic!("expected incident-board's description, got {listed:?}"));
        assert!(
            !description.trim().is_empty(),
            "expected a non-empty description, got {listed:?}"
        );
        let href = listed.open_href().unwrap_or_else(|| {
            panic!(
                "expected an `a[data-vm-open]` for incident-board, got\n{}",
                page.describe()
            )
        });
        assert_eq!(
            href,
            format!("{}/", self.at.app_origin(reference::APPLICATION)),
            "expected the Dashboard's link to the Application address"
        );
        assert_eq!(last.response.status, 200, "{}", page.describe());

        let asked = self.at.provider.requests().len();
        let steps = hedy_browser.navigate(&browser::url(&href));
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(
            &last.response,
            "Hedy opening incident-board from the Dashboard",
        );
        assert!(
            last.response.status == 200 && last.url == self.at.app_url(reference::APPLICATION, "/"),
            "expected Hedy's Dashboard link to land on incident-board's `/` with 200\n{}",
            describe_steps(&steps)
        );
        let provider = self.at.provider.address();
        let provider_ip = provider.ip().to_string();
        assert!(
            steps.iter().all(|step| {
                step.url.host_str() != Some(provider_ip.as_str())
                    || step.url.port() != Some(provider.port())
            }),
            "expected no step to visit the identity provider\n{}",
            describe_steps(&steps)
        );
        assert_eq!(
            self.at.provider.requests().len(),
            asked,
            "expected the Dashboard's link to need no second provider authorization\n{}",
            describe_steps(&steps)
        );
        let incidents = reference::assert_http_incidents(
            &last.response,
            200,
            "Hedy opening incident-board from the Dashboard",
        );
        self.assert_note_on_incident_one(
            &incidents,
            self.shared_note_id,
            &self.shared_updated,
            "Hedy sees Grace's edited note",
        );
        let records = self.at.vm.records_of(&last.response);
        assert_eq!(
            records.request["application"],
            json!(reference::APPLICATION)
        );
        assert_eq!(records.request["user"], json!(HEDY));
        assert_eq!(records.request["version"], json!(1));
        records.assert_host_saw_only(HEDY, reference::APPLICATION);
        record_response_request(&mut self.hedy_open_request, last.response.request_id());

        let signed_in = self.at.sign_in_tool(&self.hedy_machine, HEDY);
        assert_eq!(signed_in["user"], json!(HEDY), "{signed_in}");
        assert!(
            has_group(&signed_in["groups"], reference::RESOURCE)
                && has_group(&signed_in["groups"], STAFF),
            "expected Hedy in devops and staff, got {signed_in}"
        );
        assert_eq!(
            signed_in["platform_administrator"],
            json!(false),
            "{signed_in}"
        );
        self.keep_text(
            "vibe sign-in as Hedy",
            &signed_in.to_string(),
            "Hedy's sign-in output",
        );
        let credential = self.hedy_machine.kept_credential(&self.at.vm);
        self.hedy_tool = Some(credential);
        assert_eq!(
            self.hedy_machine.credential_files().len(),
            1,
            "expected Hedy's machine to keep one credential file"
        );
        let run = self.hedy_machine.run(&["applications", "--json"]);
        self.keep_run(&run, "vibe applications as Hedy");
        let applications = run.ok_json();
        let apps = applications["applications"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `applications` an array, got {applications}"));
        assert_eq!(
            apps.len(),
            1,
            "expected only incident-board, got {applications}"
        );
        let app = &apps[0];
        assert_eq!(app["name"], json!(reference::APPLICATION), "{app}");
        assert_eq!(
            app["address"],
            json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
            "{app}"
        );
        assert_eq!(app["contributor"], json!(false), "{app}");
        assert_eq!(app["serving_version"], json!(1), "{app}");
        assert_eq!(app["disabled"], json!(false), "{app}");
        assert_eq!(app["description"], json!(description), "{app}");

        self.assert_no_sensitive_in_machine(&self.hedy_machine, "step 7 Hedy's machine");
        self.assert_no_sensitive_in_machine(&self.ada_machine, "step 7 Ada's machine");
        self.assert_no_sensitive_in_machine(&self.dana_machine, "step 7 Dana's machine");
    }

    fn install_fixture(
        &mut self,
        credential: &str,
        name: &str,
        fixture: &str,
        declared: &[(&str, &str)],
    ) {
        let created = sessions::post_as_tool(
            &self.at,
            credential,
            "/v1/applications",
            &json!({ "name": name }),
        );
        self.keep_response(&created, &format!("creating fixture Application {name}"));
        assert_eq!(
            created.status,
            201,
            "expected `201` creating fixture Application {name}\n{}",
            created.describe()
        );
        let sent = sessions::post_as_tool(
            &self.at,
            credential,
            &format!("/v1/applications/{name}/versions"),
            &version_body_declaring(&fixture_bundle(fixture), declared),
        );
        self.keep_response(&sent, &format!("sending fixture Version for {name}"));
        assert_eq!(
            sent.status,
            201,
            "expected `201` sending {fixture} as {name}'s Version\n{}",
            sent.describe()
        );
        let shared = sessions::post_as_tool(
            &self.at,
            credential,
            &format!("/v1/applications/{name}/sharing"),
            &add(&[everyone()]),
        );
        self.keep_response(&shared, &format!("sharing fixture Application {name}"));
        assert_eq!(
            shared.status,
            200,
            "expected `200` sharing {name} with everyone\n{}",
            shared.describe()
        );
    }

    fn step_8_refusals_hostile_fixtures_and_operation_log(&mut self) {
        let credential = self
            .dana_tool
            .clone()
            .unwrap_or_else(|| panic!("step 3 made Dana's tool credential"));
        self.install_fixture(&credential, "probe", "query.js", &[]);
        self.install_fixture(
            &credential,
            "forger",
            "query-hostile.js",
            &[(reference::RESOURCE, "read")],
        );

        // 8b. Mallory has Application access through Group staff but no Grant.
        let mut mallory_browser = self.at.browser_as(MALLORY);
        let steps =
            mallory_browser.navigate(&self.at.app_url(reference::APPLICATION, "/incidents"));
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(&last.response, "Mallory's GET /incidents refusal");
        assert_eq!(
            last.response.status,
            403,
            "expected Mallory refused with 403\n{}",
            describe_steps(&steps)
        );
        assert_eq!(
            last.url,
            self.at.app_url(reference::APPLICATION, "/incidents"),
            "expected Mallory to land on incident-board's /incidents after signing in\n{}",
            describe_steps(&steps)
        );
        reference::assert_no_grant(
            403,
            &last.response.json(),
            MALLORY,
            "Mallory's GET /incidents",
        );
        let refused_text = last.response.text();
        for hidden in [
            "Disk full on db-7",
            self.db.row_marker.as_str(),
            self.shared_original.as_str(),
            self.shared_updated.as_str(),
            self.local_note_body.as_str(),
        ] {
            assert!(
                !refused_text.contains(hidden),
                "expected Mallory's refusal to disclose nothing (found {hidden:?}), got {refused_text}"
            );
        }
        let records = self.at.vm.records_of(&last.response);
        assert_eq!(
            records.request["application"],
            json!(reference::APPLICATION)
        );
        assert_eq!(records.request["user"], json!(MALLORY));
        assert_eq!(records.request["version"], json!(1));
        records.assert_host_saw_only(MALLORY, reference::APPLICATION);
        record_response_request(
            &mut self.mallory_refused_request,
            last.response.request_id(),
        );

        // 8c. The undeclared Resource fixture, as Hedy (a granted User, so the
        // refusal is about the declaration, not a missing Grant).
        let mut hedy_browser = self.at.browser_as(HEDY);
        let steps = self.at.sign_in(&mut hedy_browser, "probe", "/whoami");
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(&last.response, "Hedy's whoami on probe");
        assert_eq!(
            last.response.status,
            200,
            "expected probe's /whoami with 200\n{}",
            describe_steps(&steps)
        );
        let whoami = last.response.json();
        let hedy_user = User::new(HEDY).in_groups(&[reference::RESOURCE, STAFF]);
        expect::assert_whoami(
            &whoami["whoami"],
            &hedy_user,
            "probe",
            1,
            &last.response.request_id(),
            "Hedy's whoami on probe",
        );
        let whoami_request = last.response.request_id();
        let whoami_records = self.at.vm.records_of(&last.response);
        whoami_records.assert_host_saw_only(HEDY, "probe");
        record_response_request(&mut self.probe_whoami_request, whoami_request);

        let probe_page = self.at.app_url("probe", "/whoami");
        let probe_url = self.at.app_url("probe", "/");
        let probe_marker = self.probe_marker.clone();
        let refused_probe = hedy_browser.fetch_json(
            &probe_page,
            "POST",
            &probe_url,
            &json!({
                "calls": [{
                    "resource": reference::RESOURCE,
                    "sql": format!("select '{probe_marker}' as probe from incidents"),
                }],
            }),
        );
        self.keep_response(
            &refused_probe,
            "Hedy's undeclared Resource refusal on probe",
        );
        reference::assert_http_json_response(&refused_probe, 200, "Hedy's POST / on probe");
        let probe_body = refused_probe.json();
        expect::assert_user(&probe_body["user"], &hedy_user, "probe's reported User");
        let answers = probe_body["answers"]
            .as_array()
            .unwrap_or_else(|| panic!("expected `answers` an array, got {probe_body}"));
        assert_eq!(answers.len(), 1, "{probe_body}");
        expect::assert_refused(
            &answers[0],
            "not-declared",
            "Hedy's undeclared query on probe",
        );
        assert_eq!(
            answers[0]["refused"]["refusal"]["resource"],
            json!(reference::RESOURCE),
            "{probe_body}"
        );
        assert!(
            answers[0].get("ok").is_none(),
            "expected no rows from the undeclared Resource, got {probe_body}"
        );
        assert!(
            !refused_probe.text().contains(&probe_marker),
            "expected the refusal not to echo the SQL marker, got {probe_body}"
        );
        let probe_records = self.at.vm.records_of(&refused_probe);
        probe_records.assert_host_saw_only(HEDY, "probe");
        record_response_request(&mut self.probe_refused_request, refused_probe.request_id());

        // 8d. The forged Trusted context fixture with an actual database
        // request: allowed control first as Hedy, then refused as Mallory.
        let steps = self.at.sign_in(&mut hedy_browser, "forger", "/at-load");
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(&last.response, "Hedy's forger /at-load");
        assert_eq!(
            last.response.status,
            200,
            "expected forger's /at-load with 200\n{}",
            describe_steps(&steps)
        );
        let forger_page = self.at.app_url("forger", "/at-load");
        let tamper_url = self.at.app_url("forger", "/tamper");
        let allowed_marker = self.forger_allowed_marker.clone();
        let allowed = hedy_browser.fetch_json(
            &forger_page,
            "POST",
            &tamper_url,
            &json!({
                "args": {
                    "resource": reference::RESOURCE,
                    "sql": format!(
                        "select '{allowed_marker}' as probe, count(*) over () as n from incidents"
                    ),
                },
            }),
        );
        self.keep_response(&allowed, "Hedy's allowed forged-context query on forger");
        reference::assert_http_json_response(&allowed, 200, "Hedy's allowed /tamper on forger");
        let allowed_body = allowed.json();
        assert!(
            allowed_body["tampered"].is_object()
                && !allowed_body["tampered"]
                    .as_object()
                    .unwrap_or(&serde_json::Map::new())
                    .is_empty(),
            "expected the fixture's tamper report, got {allowed_body}"
        );
        let allowed_rows = allowed_body["answer"]["ok"]["rows"]
            .as_array()
            .unwrap_or_else(|| {
                panic!("expected rows from Hedy's allowed query on forger, got {allowed_body}")
            });
        assert!(
            allowed_rows.iter().any(|row| {
                row.as_array()
                    .and_then(|cells| cells.first())
                    .and_then(Value::as_str)
                    == Some(allowed_marker.as_str())
            }),
            "expected the allowed query's marker row, got {allowed_body}"
        );
        assert!(
            !allowed.text().contains("it-admin"),
            "expected the forged identity absent from the response, got {allowed_body}"
        );
        let allowed_records = self.at.vm.records_of(&allowed);
        allowed_records.assert_host_saw_only(HEDY, "forger");
        assert_eq!(
            allowed_records.request["user"],
            json!(HEDY),
            "expected the actual User Hedy on the request record"
        );
        record_response_request(&mut self.forger_allowed_request, allowed.request_id());

        let steps = self.at.sign_in(&mut mallory_browser, "forger", "/at-load");
        let last = steps.last().unwrap_or_else(|| panic!("no steps"));
        self.keep_response(&last.response, "Mallory's forger /at-load");
        assert_eq!(
            last.response.status,
            200,
            "expected Mallory to open forger's /at-load\n{}",
            describe_steps(&steps)
        );
        let refused_marker = self.forger_refused_marker.clone();
        let refused_forger = mallory_browser.fetch_json(
            &forger_page,
            "POST",
            &tamper_url,
            &json!({
                "args": {
                    "resource": reference::RESOURCE,
                    "sql": format!("select '{refused_marker}' as probe from incidents"),
                },
            }),
        );
        self.keep_response(
            &refused_forger,
            "Mallory's forged-context refusal on forger",
        );
        reference::assert_http_json_response(&refused_forger, 200, "Mallory's /tamper on forger");
        let refused_body = refused_forger.json();
        assert!(
            refused_body["tampered"].is_object()
                && !refused_body["tampered"]
                    .as_object()
                    .unwrap_or(&serde_json::Map::new())
                    .is_empty(),
            "expected the fixture's tamper report, got {refused_body}"
        );
        expect::assert_refused(
            &refused_body["answer"],
            "no-grant",
            "Mallory's forged-context query on forger",
        );
        let refusal = &refused_body["answer"]["refused"]["refusal"];
        assert_eq!(
            refusal["resource"],
            json!(reference::RESOURCE),
            "{refused_body}"
        );
        assert_eq!(refusal["user"], json!(MALLORY), "{refused_body}");
        assert_eq!(refusal["needed"], json!("read"), "{refused_body}");
        assert!(refusal["held"].is_null(), "{refused_body}");
        assert!(
            !refused_forger.text().contains(&refused_marker),
            "expected the refusal not to echo the SQL marker, got {refused_body}"
        );
        assert!(
            !refused_forger.text().contains("it-admin"),
            "expected the forged identity absent from the refusal, got {refused_body}"
        );
        let refused_records = self.at.vm.records_of(&refused_forger);
        refused_records.assert_host_saw_only(MALLORY, "forger");
        assert_eq!(refused_records.request["user"], json!(MALLORY));
        record_response_request(
            &mut self.forger_refused_request,
            refused_forger.request_id(),
        );

        // The control marker reached Postgres; the refused marker statements
        // never did. The control is checked first so the statement log is
        // shown to be working before relying on absence.
        self.db
            .assert_received(&allowed_marker, "Hedy's allowed control query on forger");
        self.db.assert_not_received(
            &probe_marker,
            "the undeclared Resource query refused on probe",
        );
        self.db
            .assert_not_received(&refused_marker, "the no-grant query refused on forger");
        self.db.assert_not_received(
            "at-load-probe",
            "the forged context fixture's no-request query at load",
        );

        // 8e. Read the whole Operation log through the real tool as Ada,
        // paging by `--before` in small pages to exercise the real OIDC path.
        // Audit each raw page before parsing it, so a leaked credential is
        // caught before any assertion can show the page.
        let mut audit_markers = self.sensitive_markers();
        for (what, credential) in [
            ("Ada's tool credential", self.ada_tool.as_ref()),
            ("Dana's tool credential", self.dana_tool.as_ref()),
            ("Hedy's tool credential", self.hedy_tool.as_ref()),
        ] {
            if let Some(credential) = credential {
                audit_markers.push((what.to_owned(), credential.clone()));
            }
        }
        let port = self.db.port();
        let mut diagnostics = std::mem::take(&mut self.diagnostics);
        let entries = admin::tool_operation_log(&self.ada_machine, &[], 7, &mut |run, context| {
            let texts = vec![
                (format!("{context} standard output"), run.stdout.clone()),
                (format!("{context} standard error"), run.stderr.clone()),
            ];
            assert_no_sensitive_values(&audit_markers, port, &texts, context);
            diagnostics.extend(texts);
        });
        self.diagnostics = diagnostics;
        let entries_text = serde_json::to_string(&entries).unwrap_or_default();
        let log_texts = vec![(
            "the Operation log as Ada read it".to_owned(),
            entries_text.clone(),
        )];
        assert_no_sensitive_values(&audit_markers, port, &log_texts, "step 8 the Operation log");
        for value in [
            self.shared_original.as_str(),
            self.shared_updated.as_str(),
            self.local_note_body.as_str(),
            probe_marker.as_str(),
            allowed_marker.as_str(),
            refused_marker.as_str(),
            "at-load-probe",
        ] {
            assert!(
                !entries_text.contains(value),
                "expected no statement, parameter or row value {value:?} in any Operation log entry, got {entries_text}"
            );
        }
        let mut by_request: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        let mut pulls: Vec<&Value> = Vec::new();
        let mut without_request: Vec<&Value> = Vec::new();
        for entry in &entries {
            if entry["operation"] == json!("structure") {
                pulls.push(entry);
                continue;
            }
            match entry["request"].as_str() {
                Some(id) => by_request.entry(id.to_owned()).or_default().push(entry),
                None => without_request.push(entry),
            }
        }

        // Pulls made by the tool: the explicit pull in step 3 and the deploy's
        // pull in step 5. They have no Application or Version.
        assert_eq!(
            pulls.len(),
            2,
            "expected exactly the two structure pulls' entries (step 3 and deploy step 5), got {pulls:?}"
        );
        let mut pull_request_ids: Vec<&str> = Vec::with_capacity(pulls.len());
        for pull in &pulls {
            let context = format!("the pull entry {pull}");
            assert!(
                pull["id"].as_u64().is_some_and(|id| id > 0),
                "{context}: expected a positive whole `id`"
            );
            blackbox::api::assert_recent_rfc3339(&pull["time"], 300, &context);
            assert_eq!(pull["operation"], json!("structure"), "{context}");
            assert_eq!(pull["actor"], json!("user"), "{context}");
            assert_eq!(pull["own_database"], json!(false), "{context}");
            assert!(pull["application"].is_null(), "{context}");
            assert!(pull["version"].is_null(), "{context}");
            assert_eq!(pull["user"], json!(DANA), "{context}");
            assert_eq!(pull["resource"], json!(reference::RESOURCE), "{context}");
            assert!(pull["statement"].is_null(), "{context}");
            assert!(pull["rows"].is_null(), "{context}");
            assert!(
                pull["duration_ms"].is_u64(),
                "{context}: expected `duration_ms` a whole number for an allowed pull, got {pull}"
            );
            assert_eq!(pull["outcome"], json!("allowed"), "{context}");
            assert!(pull["reason"].is_null(), "{context}");
            assert!(pull["error"].is_null(), "{context}");
            assert!(pull["transaction"].is_null(), "{context}");
            assert_eq!(
                pull["through"]["group"],
                json!(reference::RESOURCE),
                "{context}"
            );
            assert_eq!(pull["through"]["source"], json!("directory"), "{context}");
            let request_id = pull["request"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| {
                    panic!("{context}: expected the pull's non-empty API request id")
                });
            pull_request_ids.push(request_id);
        }
        assert_eq!(
            pull_request_ids.len(),
            2,
            "expected a request id on each of the two pull entries"
        );

        let gateway_requests = [
            (
                "Dana's first read after deploy",
                self.dana_deploy_check_request.as_str(),
            ),
            ("Grace's first read", self.grace_initial_request.as_str()),
            ("Grace's note create", self.grace_create_request.as_str()),
            ("Grace's note update", self.grace_update_request.as_str()),
            (
                "Grace's read after editing",
                self.grace_final_request.as_str(),
            ),
            ("Grace's history read", self.grace_history_request.as_str()),
            (
                "Hedy's read from the Dashboard link",
                self.hedy_open_request.as_str(),
            ),
            (
                "Mallory's no-grant refusal on incident-board",
                self.mallory_refused_request.as_str(),
            ),
            ("Hedy's whoami on probe", self.probe_whoami_request.as_str()),
            (
                "Hedy's undeclared Resource refusal on probe",
                self.probe_refused_request.as_str(),
            ),
            (
                "Hedy's allowed forged-context query on forger",
                self.forger_allowed_request.as_str(),
            ),
            (
                "Mallory's forged-context refusal on forger",
                self.forger_refused_request.as_str(),
            ),
        ];
        let mut seen_request_ids: BTreeSet<&str> = BTreeSet::new();
        for (what, id) in gateway_requests {
            assert!(
                !id.is_empty(),
                "expected {what} to carry a non-empty actual response request id"
            );
            assert!(
                seen_request_ids.insert(id),
                "expected every actual response request id to be distinct, but {what} repeats one already seen"
            );
        }
        for (index, id) in pull_request_ids.iter().enumerate() {
            assert!(
                seen_request_ids.insert(id),
                "expected each pull Operation log entry's request id to be distinct, but pull entry {index} repeats one already seen"
            );
        }
        assert_eq!(
            seen_request_ids.len(),
            gateway_requests.len() + pull_request_ids.len(),
            "expected every actual response and pull request id to be distinct"
        );

        let expected_requests: Vec<&str> = gateway_requests
            .iter()
            .filter_map(|(what, id)| (*what != "Hedy's whoami on probe").then_some(*id))
            .collect();
        for id in &expected_requests {
            assert!(
                by_request.contains_key(*id),
                "expected Operation log entries for request {id:?}"
            );
        }
        for id in by_request.keys() {
            assert!(
                expected_requests.contains(&id.as_str()),
                "expected no unexpected Operation log request id {id:?}: {:?}",
                by_request[id]
            );
        }
        assert!(
            !by_request.contains_key(self.probe_whoami_request.as_str()),
            "expected a whoami call alone to create no Operation log entry, got {:?}",
            by_request.get(self.probe_whoami_request.as_str())
        );

        self.assert_read_request(
            &by_request,
            &self.dana_deploy_check_request,
            DANA,
            "Dana's first read after deploy",
        );
        self.assert_read_request(
            &by_request,
            &self.grace_initial_request,
            sessions::GRACE,
            "Grace's first read",
        );
        self.assert_read_request(
            &by_request,
            &self.grace_final_request,
            sessions::GRACE,
            "Grace's read after editing",
        );
        self.assert_read_request(
            &by_request,
            &self.hedy_open_request,
            HEDY,
            "Hedy's read from the Dashboard link",
        );
        self.assert_note_write_request(
            &by_request,
            &self.grace_create_request,
            sessions::GRACE,
            "Grace's note create",
        );
        self.assert_note_update_request(
            &by_request,
            &self.grace_update_request,
            sessions::GRACE,
            "Grace's note update",
        );
        self.assert_history_request(&by_request, &self.grace_history_request, sessions::GRACE);
        self.assert_refused_request(
            &by_request,
            &self.mallory_refused_request,
            MALLORY,
            reference::APPLICATION,
            "no-grant",
            "Mallory's no-grant refusal on incident-board",
        );
        self.assert_refused_request(
            &by_request,
            &self.probe_refused_request,
            HEDY,
            "probe",
            "not-declared",
            "Hedy's undeclared Resource refusal on probe",
        );
        self.assert_single_allowed_request(
            &by_request,
            &self.forger_allowed_request,
            HEDY,
            "forger",
            "Hedy's allowed forged-context query on forger",
        );
        self.assert_refused_request(
            &by_request,
            &self.forger_refused_request,
            MALLORY,
            "forger",
            "no-grant",
            "Mallory's forged-context no-grant refusal on forger",
        );

        // The query-hostile fixture's module-load query runs for each of its
        // four HTTP requests (Hedy's and Mallory's `/at-load` and `/tamper`):
        // exactly four no-request refusal entries, each naming no forged
        // identity and targeting forger's devops Resource.
        assert_eq!(
            without_request.len(),
            4,
            "expected exactly the four fixture at-load/no-request entries for forger's four requests, got {without_request:#?}"
        );
        let mut no_request_ids = BTreeSet::new();
        for entry in &without_request {
            let context = format!("an Operation log entry with no request: {entry}");
            let id = entry["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .unwrap_or_else(|| panic!("{context}: expected a positive whole `id`"));
            assert_eq!(entry["application"], json!("forger"), "{context}");
            assert_eq!(entry["version"], json!(1), "{context}");
            assert_eq!(entry["actor"], json!("user"), "{context}");
            assert_eq!(entry["operation"], json!("query"), "{context}");
            assert_eq!(entry["own_database"], json!(false), "{context}");
            assert!(entry["request"].is_null(), "{context}");
            assert!(entry["user"].is_null(), "{context}");
            assert_eq!(entry["resource"], json!(reference::RESOURCE), "{context}");
            assert_eq!(entry["outcome"], json!("refused"), "{context}");
            assert_eq!(entry["reason"], json!("no-request"), "{context}");
            assert!(entry["error"].is_null(), "{context}");
            assert!(
                entry["rows"].is_null() && entry["duration_ms"].is_null(),
                "{context}"
            );
            assert!(entry["through"].is_null(), "{context}");
            assert!(entry["transaction"].is_null(), "{context}");
            let statement = entry["statement"]
                .as_str()
                .unwrap_or_else(|| panic!("{context}: expected `statement` a string"));
            assert!(
                !statement.is_empty() && statement.contains("incidents"),
                "{context}: expected the fixture's query statement, got {statement:?}"
            );
            assert!(
                !statement.contains("at-load-probe"),
                "{context}: expected the statement without its literal value"
            );
            assert!(no_request_ids.insert(id), "{context}: duplicate entry id");
            for forged in ["it-admin", "platform-admins", "readers", "writers"] {
                assert!(
                    !entry.to_string().contains(forged),
                    "{context}: expected no forged identity {forged:?}"
                );
            }
        }
        assert_eq!(
            no_request_ids.len(),
            without_request.len(),
            "expected each no-request entry to have a distinct positive id"
        );

        // No Operation log statement names the forged fixture identity.
        for entry in &entries {
            for forged in ["it-admin", "platform-admins", "readers", "writers"] {
                let statement = entry["statement"].as_str().unwrap_or_default();
                assert!(
                    !statement.contains(forged),
                    "expected no forged identity {forged:?} in an Operation log statement: {entry}"
                );
            }
        }

        self.assert_final_audit();
    }

    fn entries_for<'a>(
        &self,
        by_request: &'a BTreeMap<String, Vec<&'a Value>>,
        request: &str,
        context: &str,
    ) -> &'a [&'a Value] {
        by_request
            .get(request)
            .map(Vec::as_slice)
            .unwrap_or_else(|| {
                panic!("{context}: expected Operation log entries for request {request:?}")
            })
    }

    fn classify_allowed_entry(
        &self,
        entry: &Value,
        request: &str,
        user: &str,
        application: &str,
        context: &str,
    ) -> LogKind {
        let own = entry["own_database"] == json!(true);
        if own {
            match entry["operation"].as_str() {
                Some("query") => {
                    assert_entry(
                        entry,
                        &Expected::own(request, user, application, "user", "query"),
                        context,
                    );
                    LogKind::OwnQuery
                }
                Some("execute") => {
                    assert_entry(
                        entry,
                        &Expected {
                            rows: Some(1),
                            ..Expected::own(request, user, application, "user", "execute")
                        },
                        context,
                    );
                    LogKind::OwnExecute
                }
                Some("history") => {
                    assert_entry(
                        entry,
                        &Expected {
                            statement: Some("history \"public\".\"notes\""),
                            rows: Some(2),
                            ..Expected::own(request, user, application, "user", "history")
                        },
                        context,
                    );
                    assert!(
                        entry.get("transaction").is_some_and(Value::is_null),
                        "{context}: expected `transaction` null on a history read, got {entry}"
                    );
                    LogKind::History
                }
                other => panic!(
                    "{context}: expected a query, execute or history operation on the own database, got {other:?} in {entry}"
                ),
            }
        } else {
            assert_entry(
                entry,
                &Expected {
                    actor: Some("user"),
                    own_database: Some(false),
                    ..Expected::allowed(request, user, application)
                },
                context,
            );
            assert_eq!(
                entry["resource"],
                json!(reference::RESOURCE),
                "{context}: expected a shared operation on {}",
                reference::RESOURCE
            );
            LogKind::SharedQuery
        }
    }

    /// Fails unless this request's entries are exactly `expected`, as a
    /// multiset of allowed entry kinds, every one naming `user`, the
    /// Application and Version 1.
    fn assert_request_kinds(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        application: &str,
        expected: &[LogKind],
        context: &str,
    ) {
        let entries = by_request
            .get(request)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut got = Vec::with_capacity(entries.len());
        for entry in entries {
            got.push(self.classify_allowed_entry(entry, request, user, application, context));
        }
        got.sort_unstable();
        let mut want = expected.to_vec();
        want.sort_unstable();
        assert_eq!(
            got, want,
            "{context}: expected exactly {expected:?} for request {request}, got {got:?}\nentries: {entries:#?}"
        );
    }

    fn assert_read_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        context: &str,
    ) {
        self.assert_request_kinds(
            by_request,
            request,
            user,
            reference::APPLICATION,
            &[LogKind::SharedQuery, LogKind::OwnQuery],
            context,
        );
    }

    fn assert_note_write_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        context: &str,
    ) {
        self.assert_request_kinds(
            by_request,
            request,
            user,
            reference::APPLICATION,
            &[LogKind::SharedQuery, LogKind::OwnExecute],
            context,
        );
    }

    fn assert_note_update_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        context: &str,
    ) {
        self.assert_request_kinds(
            by_request,
            request,
            user,
            reference::APPLICATION,
            &[LogKind::SharedQuery, LogKind::OwnQuery, LogKind::OwnExecute],
            context,
        );
    }

    fn assert_history_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
    ) {
        self.assert_request_kinds(
            by_request,
            request,
            user,
            reference::APPLICATION,
            &[LogKind::SharedQuery, LogKind::OwnQuery, LogKind::History],
            "Grace's history request",
        );
    }

    fn assert_refused_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        application: &str,
        reason: &str,
        context: &str,
    ) {
        let entries = self.entries_for(by_request, request, context);
        assert_eq!(
            entries.len(),
            1,
            "{context}: expected exactly one refused entry, got {entries:?}"
        );
        let entry = entries[0];
        assert_entry(
            entry,
            &Expected {
                actor: Some("user"),
                own_database: Some(false),
                ..Expected::refused(request, user, application, reason)
            },
            context,
        );
        assert!(
            entry.get("through").is_none_or(Value::is_null),
            "{context}: expected `through` null for a refusal before any Grant was held, got {entry}"
        );
    }

    fn assert_single_allowed_request(
        &self,
        by_request: &BTreeMap<String, Vec<&Value>>,
        request: &str,
        user: &str,
        application: &str,
        context: &str,
    ) {
        self.assert_request_kinds(
            by_request,
            request,
            user,
            application,
            &[LogKind::SharedQuery],
            context,
        );
    }

    fn assert_final_audit(&self) {
        let context = "the eight-step walk's final credential audit";
        self.assert_no_sensitive_in(&self.diagnostics, context);
        self.assert_no_sensitive_in_machine(&self.ada_machine, context);
        self.assert_no_sensitive_in_machine(&self.dana_machine, context);
        self.assert_no_sensitive_in_machine(&self.hedy_machine, context);
        self.assert_no_sensitive_in_project(context);

        let ada = self
            .ada_tool
            .as_ref()
            .unwrap_or_else(|| panic!("Ada's tool credential was made in step 2"));
        let dana = self
            .dana_tool
            .as_ref()
            .unwrap_or_else(|| panic!("Dana's tool credential was made in step 3"));
        let hedy = self
            .hedy_tool
            .as_ref()
            .unwrap_or_else(|| panic!("Hedy's tool credential was made in step 7"));
        assert!(
            ada != dana && ada != hedy && dana != hedy,
            "{context}: expected each person their own tool credential"
        );
        assert!(
            !ada.is_empty() && !dana.is_empty() && !hedy.is_empty(),
            "{context}: expected non-empty tool credentials"
        );
        let people_and_credentials = [
            ("Ada", ada, &self.ada_machine),
            ("Dana", dana, &self.dana_machine),
            ("Hedy", hedy, &self.hedy_machine),
        ];
        let machines = [
            ("Ada", &self.ada_machine),
            ("Dana", &self.dana_machine),
            ("Hedy", &self.hedy_machine),
        ];
        for (who, credential, own) in people_and_credentials {
            assert!(
                !own.files_holding(credential).is_empty(),
                "{context}: expected {who}'s own machine to keep {who}'s tool credential"
            );
            for (other, machine) in machines {
                if other != who {
                    let files = machine.files_holding(credential);
                    assert!(
                        files.is_empty(),
                        "{context}: expected {who}'s tool credential not on {other}'s machine, found {files:?}"
                    );
                }
            }
            let project_files = local::files_holding(&self.project.dir, credential.as_bytes());
            assert!(
                project_files.is_empty(),
                "{context}: expected {who}'s tool credential not in project files, found {project_files:?}"
            );
            for (whence, text) in &self.diagnostics {
                assert!(
                    !text.contains(credential.as_str()),
                    "{context}: expected {who}'s tool credential not in {whence}"
                );
            }
        }

        let mut log_values: Vec<String> = self
            .sensitive_markers()
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        log_values.extend([ada.clone(), dana.clone(), hedy.clone()]);
        let issued = self.at.provider.issued();
        for token in &issued {
            for (whence, text) in &self.diagnostics {
                assert!(
                    !text.contains(token.as_str()),
                    "{context}: expected a provider code or token not in {whence}"
                );
            }
        }
        log_values.extend(issued);
        self.at.assert_none_in_log(&log_values, context);

        let mut platform_secrets: Vec<(String, String)> = self
            .sensitive_markers()
            .into_iter()
            .filter(|(what, _)| {
                what == "the setup credential"
                    || what == "the OIDC client secret"
                    || what == "the installation key"
                    || what == "a password"
            })
            .collect();
        platform_secrets.extend([
            ("Ada's tool credential".to_owned(), ada.clone()),
            ("Dana's tool credential".to_owned(), dana.clone()),
            ("Hedy's tool credential".to_owned(), hedy.clone()),
        ]);
        for (what, value) in platform_secrets {
            let holding = tool::platform_tables_holding(self.at.vm.platform(), &value);
            assert!(
                holding.is_empty(),
                "{context}: expected the platform database not to hold {what} in clear, but these tables hold it: {holding:?}"
            );
        }
    }
}

#[test]
fn one_installation_from_setup_to_the_operation_log() {
    let mut walk = Walk::start();
    walk.step_1_observe_unconnected();
    walk.step_2_setup_connects_oidc_and_registers();
    walk.step_3_builder_creates_pulls_generates_and_checks();
    walk.step_4_local_stand_in_run_preserves_local_note();
    walk.step_5_commit_deploy_and_verify_first_version();
    walk.step_6_grace_writes_edits_and_reads_history();
    walk.step_7_hedy_finds_app_on_dashboard_and_with_her_tool();
    walk.step_8_refusals_hostile_fixtures_and_operation_log();
}
