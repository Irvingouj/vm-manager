//! A call past `request-operations` through the SDK (CONTRACT.md, "Limits
//! per request: One request's calls, in all": "Through the SDK the answer
//! is the error any other `limit` is, its `limit` `\"operations\"`"). The
//! types' half is `sdk-types/projects/main/cases/limit-operations.ts`.
//!
//! Red now: there is no `/v1/limits`, so the `set` fails.

use blackbox::http::form_encode;
use blackbox::limits::set;
use blackbox::outbound::Setup;
use blackbox::people::bob;
use blackbox::sdk::{SDK_REQUEST_TIMEOUT, built, install};

const APP: &str = "sdk-outbound";

#[test]
fn a_call_past_request_operations_rejects_with_the_sdk_s_limit_error_operations() {
    let built = built("outbound");
    let o = Setup::new(&[]).start(&[]);
    install(&o.vm, &built);
    let origin = o.origin();
    // One call a request: the first `fetch` (refused, the host is not
    // listed) is the one, the second is past it.
    set(&o.vm, "request-operations", 1);
    let response =
        o.vm.request(
            APP,
            &format!("/caught-twice?url={}", form_encode(&origin.url("/x"))),
        )
        .as_user(&bob())
        .timeout(SDK_REQUEST_TIMEOUT)
        .send();
    assert_eq!(response.status, 200, "{}", response.describe());
    let caught = response.json();
    assert_eq!(caught["name"], "PlatformError", "{caught}");
    assert_eq!(caught["isFailed"], true, "not a refusal: {caught}");
    assert_eq!(caught["errorCode"], "limit", "{caught}");
    assert_eq!(caught["detail"]["limit"], "operations", "{caught}");
    origin.assert_untouched("a call past the count");
}
