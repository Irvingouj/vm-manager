//! A partial report is useful even when the one signed discovery fails.
//! Only validated metadata and the User's Resource access leave discovery.

use authz::AccessLevel;
use hyper::{HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};

use super::{Done, Ending, Exit, Sign, Theirs, client, signed_in, template};
use crate::api::wire::{
    Availability, FILE_LIMIT, PRIVATE_STORAGE, RELEASE, REQUEST_LIMIT, ResourcesView,
};
use crate::api_path::ApiPath;
use crate::body::MAX_REQUEST_BODY_BYTES;
use crate::resources::{ResourceKind, ResourceName};
use crate::storage::FILE_BYTES;

const VERSION: &str = env!("CARGO_PKG_VERSION");

words! { Scope { User => "user", Application => "application", Shared => "shared" } }
words! { Simulation { Simulated => "simulated" } }

#[derive(Serialize, Deserialize)]
struct Report<'a> {
    schema: u8,
    tool_version: &'a str,
    sdk: Sdk<'a>,
    local: Local,
    installation: Installation,
    resources: Option<Vec<Resource>>,
    learn_more: [&'a str; 4],
}

#[derive(Serialize, Deserialize)]
struct Sdk<'a> {
    bundled_version: &'a str,
    storage: [Scope; 3],
    postgres: bool,
}

#[derive(Serialize, Deserialize)]
struct Local {
    storage: Simulation,
    postgres: Simulation,
    file_bytes: u64,
    request_body_bytes: usize,
}

#[derive(Serialize, Deserialize)]
struct Installation {
    status: Availability,
    version: Option<String>,
    matches_tool: Option<bool>,
    file_bytes: Option<u64>,
    request_body_bytes: Option<u64>,
    private_storage: Availability,
    storage: Availability,
    postgres: Availability,
}

#[derive(Serialize, Deserialize)]
struct Resource {
    name: ResourceName,
    kind: ResourceKind,
    your_access: Option<AccessLevel>,
    status: Availability,
}

// Reject ambiguous headers as a whole, independently for each fact.
pub(super) fn single<'a>(headers: &'a HeaderMap, field: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(field).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn decimal(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())?
}

// Only the platform's numeric major.minor.patch release format is public.
fn release(value: &str) -> Option<String> {
    let mut parts = value.split('.');
    for _ in 0..3 {
        let part = parts.next()?;
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        decimal(part)?;
    }
    parts.next().is_none().then(|| value.to_owned())
}

impl Installation {
    fn from_headers(headers: &HeaderMap) -> Self {
        let version = single(headers, RELEASE).and_then(release);
        Self {
            status: Availability::Available,
            matches_tool: version.as_deref().map(|v| v == VERSION),
            version,
            file_bytes: single(headers, FILE_LIMIT).and_then(decimal),
            request_body_bytes: single(headers, REQUEST_LIMIT).and_then(decimal),
            private_storage: single(headers, PRIVATE_STORAGE)
                .and_then(Availability::of)
                .filter(|v| matches!(v, Availability::Available | Availability::Unavailable))
                .unwrap_or(Availability::Unknown),
            storage: Availability::Unavailable,
            postgres: Availability::Unavailable,
        }
    }
}

enum Discovery {
    Listed {
        installation: Installation,
        resources: Vec<Resource>,
    },
    Refused,
    Unknown,
}

async fn discover() -> Discovery {
    let kept = match signed_in() {
        Ok(kept) => kept,
        Err(e) if e.code == Exit::NotSignedIn.number() => return Discovery::Refused,
        Err(_) => return Discovery::Unknown,
    };
    let Ok(client::WithHeaders { reply, headers }) = client::with_headers(
        &kept.at(),
        Method::GET,
        &ApiPath::Resources.target(),
        Sign::Credential(&kept.credential),
        None,
        client::ANSWER_TIMEOUT,
    )
    .await
    else {
        return Discovery::Unknown;
    };
    match reply.status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Discovery::Refused,
        StatusCode::OK => (),
        _ => return Discovery::Unknown,
    }
    let Some(list) = reply
        .json
        .and_then(|value| value.to::<ResourcesView<'static>>().ok())
    else {
        return Discovery::Unknown;
    };
    let mut installation = Installation::from_headers(&headers);
    // Bounded by the client's response limit. Reject the entire list if an
    // invalid entry would make either kind appear absent.
    let mut resources = Vec::with_capacity(list.resources.len());
    for read in list.resources {
        let Ok(name) = ResourceName::try_from(read.face.name.into_owned()) else {
            return Discovery::Unknown;
        };
        if kept.credential.appears_in(&name) {
            return Discovery::Unknown;
        }
        match read.face.kind {
            ResourceKind::Storage if read.your_access == Some(AccessLevel::Structure) => {
                return Discovery::Unknown;
            }
            ResourceKind::Storage => installation.storage = Availability::Available,
            ResourceKind::Postgres => installation.postgres = Availability::Available,
        }
        resources.push(Resource {
            name,
            kind: read.face.kind,
            your_access: read.your_access,
            status: if read.your_access.is_some() {
                Availability::Available
            } else {
                Availability::Refused
            },
        });
    }
    Discovery::Listed {
        installation,
        resources,
    }
}

pub(super) async fn run() -> Result<Done, Ending> {
    let (installation, resources) = match discover().await {
        Discovery::Listed {
            installation,
            resources,
        } => (installation, Some(resources)),
        failure => (
            Installation {
                status: if matches!(failure, Discovery::Refused) {
                    Availability::Refused
                } else {
                    Availability::Unknown
                },
                version: None,
                matches_tool: None,
                file_bytes: None,
                request_body_bytes: None,
                storage: Availability::Unknown,
                postgres: Availability::Unknown,
                private_storage: Availability::Unknown,
            },
            None,
        ),
    };
    let report = Report {
        schema: 1,
        tool_version: VERSION,
        sdk: Sdk {
            bundled_version: template::SDK,
            storage: [Scope::User, Scope::Application, Scope::Shared],
            postgres: true,
        },
        local: Local {
            storage: Simulation::Simulated,
            postgres: Simulation::Simulated,
            file_bytes: FILE_BYTES,
            request_body_bytes: MAX_REQUEST_BODY_BYTES,
        },
        installation,
        resources,
        learn_more: [
            "vibe docs storage",
            "vibe docs database",
            "vibe docs testing",
            "vibe resources",
        ],
    };
    Ok(Done::of(&report, report.text())?)
}

impl Report<'_> {
    fn text(&self) -> String {
        let mut text = String::new();
        say!(
            text,
            "vibe {} · Bundled SDK {}: user, application and shared Storage; Postgres",
            self.tool_version,
            self.sdk.bundled_version
        );
        say!(
            text,
            "Local: simulated Storage and Postgres. Runtime limits: {} bytes per file, {} bytes per request body.",
            self.local.file_bytes,
            self.local.request_body_bytes
        );
        let site = &self.installation;
        say!(text, "Installation: {}", site.status.word());
        match site.status {
            Availability::Refused => say!(text, "Run vibe sign-in and check your access."),
            Availability::Unknown => say!(
                text,
                "Check your network connection and the installation's response."
            ),
            _ => (),
        }
        let matching = match site.matches_tool {
            Some(true) => "matches the tool",
            Some(false) => "differs from the tool",
            None => "match unknown",
        };
        say!(
            text,
            "  Version: {} ({matching})",
            Theirs::from(site.version.as_deref().unwrap_or("unknown"))
        );
        let bytes = |limit: Option<u64>| {
            limit.map_or_else(|| "unknown".to_owned(), |n| format!("{n} bytes"))
        };
        say!(
            text,
            "  File limit: {}; request body limit: {}",
            bytes(site.file_bytes),
            bytes(site.request_body_bytes)
        );
        say!(
            text,
            "  Private Storage: {}; shared Storage: {}; shared Postgres: {}",
            site.private_storage.word(),
            site.storage.word(),
            site.postgres.word()
        );
        if let Some(resources) = &self.resources {
            say!(
                text,
                "Your access to registered Resources ({}):",
                resources.len()
            );
            for r in resources {
                say!(
                    text,
                    "  {} ({}): {} ({})",
                    Theirs::from(r.name.as_str()),
                    r.kind.word(),
                    r.status.word(),
                    r.your_access.map_or("no Grant", |a| a.word())
                );
            }
            say!(
                text,
                "Application operations also depend on the Manifest and the calling User."
            );
        }
        say!(text, "Learn more: {}", self.learn_more.join(", "));
        text
    }
}
