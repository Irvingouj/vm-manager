//! The fixed world of the eight-step walk: one fresh installation, one
//! shared database, one project directory and the audit that collects every
//! diagnostic for the credential checks, plus the small value helpers the
//! step modules share.

use serde_json::{Value, json};

use blackbox::Response;
use blackbox::oidc::{Person, Provider};
use blackbox::reference;
use blackbox::sdk::TempProject;
use blackbox::sessions::{self, Installation, oidc_options};
use blackbox::shared_database::SharedDatabase;

use crate::audit::Audit;
use crate::steps::LocalEvidence;

/// Dana: the Builder, in the `devops` Group.
pub const DANA: &str = "00u-dana-1903";
/// Hedy: the colleague in `devops` and `staff`, who never wrote the note.
pub const HEDY: &str = "00u-hedy-1914";
/// Mallory: in `staff` (so the Application is shared) but not `devops`.
pub const MALLORY: &str = "00u-mallory-1910";
pub const STAFF: &str = "staff";
pub const DESCRIPTION: &str = "Incidents of the DevOps team";
pub const OWNER: &str = "The DevOps team";
pub const CONTACT: &str = "Dana Ops, #devops-access on chat";

pub fn people() -> Vec<Person> {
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

pub fn has_group(value: &Value, group: &str) -> bool {
    value
        .as_array()
        .is_some_and(|groups| groups.iter().any(|g| g.as_str() == Some(group)))
}

/// The non-empty request id of an actual HTTP response, for matching it to
/// the Operation log.
pub fn response_request(response: &Response) -> String {
    let id = response.request_id();
    assert!(
        !id.is_empty(),
        "expected an actual response to carry a non-empty request id"
    );
    id
}

pub fn incident_ids(incidents: &[Value]) -> Vec<u64> {
    incidents
        .iter()
        .map(|incident| {
            incident["id"].as_u64().unwrap_or_else(|| {
                panic!("expected each incident to have a positive numeric id, got {incident}")
            })
        })
        .collect()
}

pub fn incident_of(incidents: &[Value], id: u64) -> &Value {
    incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(id))
        .unwrap_or_else(|| panic!("expected incident {id} in {incidents:?}"))
}

pub fn notes_of(incident: &Value) -> Vec<Value> {
    incident["notes"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("expected incident {incident} to have `notes` as an array"))
}

/// The walk's one installation, shared database, project directory and
/// audit.
pub struct World {
    pub at: Installation,
    pub db: SharedDatabase,
    pub project: TempProject,
    pub audit: Audit,
}

impl World {
    pub fn start() -> Self {
        let provider = Provider::start(&people());
        let at = Installation::unconnected(provider, &oidc_options());
        let db = SharedDatabase::create();
        let mut audit = Audit::new(db.port());
        audit.add_connection_marker(
            "the OIDC client secret",
            at.provider.client_secret().expose().to_owned(),
        );
        if let Some(key) = at.key() {
            audit.add_connection_marker("the installation key", key.expose().to_owned());
        }
        for (what, value) in blackbox::resources::secrets_of(&db, &[&db.reader]) {
            audit.add_connection_marker(&what, value);
        }
        Self {
            at,
            db,
            project: TempProject::new("eight-step-walk"),
            audit,
        }
    }

    /// Fails unless `incidents` are the deployed shared database's two open
    /// incidents (`1` and `3`) with no local test row or note marker in them.
    pub fn assert_deployed_incidents(
        &self,
        incidents: &[Value],
        local: &LocalEvidence,
        context: &str,
    ) {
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
        for hidden in ["Login page slow", local.note_body.as_str()] {
            assert!(
                !text.contains(hidden),
                "{context}: expected closed incident or local note {hidden:?} absent, got {text}"
            );
        }
        for id in &local.local_incident_ids {
            assert!(
                !ids.contains(id),
                "{context}: expected no local incident id {id} in deployed incidents, got {incidents:?}"
            );
        }
        for title in &local.local_incident_titles {
            assert!(
                !text.contains(title.as_str()),
                "{context}: expected no local incident title {title:?} in deployed incidents, got {text}"
            );
        }
    }

    pub fn assert_no_notes(&self, incidents: &[Value], local: &LocalEvidence, context: &str) {
        self.assert_deployed_incidents(incidents, local, context);
        for incident in incidents {
            let notes = notes_of(incident);
            assert!(
                notes.is_empty(),
                "{context}: expected no notes on deployed incidents, got {incident}"
            );
        }
    }

    pub fn assert_note_on_incident_one(
        &self,
        incidents: &[Value],
        note_id: u64,
        body: &str,
        local: &LocalEvidence,
        context: &str,
    ) {
        self.assert_deployed_incidents(incidents, local, context);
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
}
