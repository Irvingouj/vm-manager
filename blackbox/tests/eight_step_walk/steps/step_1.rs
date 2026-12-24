//! Step 1: start with sign-in unconnected and observe that state through the
//! installation API.

use blackbox::DOMAIN;
use blackbox::connection;
use blackbox::reference;
use serde_json::json;

use crate::steps::StartEvidence;
use crate::world::World;

pub fn step_1_observe_unconnected(world: &mut World) -> StartEvidence {
    let answer = connection::installation_of(&world.at.vm);
    world
        .audit
        .keep_response(&answer, "GET /v1/installation before OIDC is connected");
    reference::assert_http_json_response(&answer, 200, "GET /v1/installation");
    let body = answer.json();
    assert_eq!(
        body,
        json!({ "domain": DOMAIN, "sign_in": "none", "sign_in_address": null }),
        "expected the installation to say sign-in is unconnected"
    );
    StartEvidence {
        sign_in: body["sign_in"].as_str().unwrap_or_default().to_owned(),
    }
}
