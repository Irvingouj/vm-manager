//! JSON-RPC envelopes and the small MCP tools surface.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::super::{Ending, Exit};
use super::commands::Tool;
use crate::open::{self, Member, ObjectOnly};

#[derive(Deserialize)]
pub(super) struct Request {
    #[serde(rename = "jsonrpc")]
    _version: Version,
    #[serde(default)]
    pub id: Member<Id>,
    pub method: String,
    // Read only after selecting the method. Preserve duplicate fields for
    // serde to reject, including duplicate argument lists.
    #[serde(default, deserialize_with = "present")]
    pub params: Option<Box<RawValue>>,
}

fn present<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<Option<Box<RawValue>>, D::Error> {
    Box::deserialize(reader).map(Some)
}

#[derive(Serialize, Deserialize)]
enum Version {
    #[serde(rename = "2.0")]
    Two,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Id {
    Text(String),
    Signed(i64),
    Unsigned(u64),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Initialize {
    protocol_version: String,
    #[serde(rename = "clientInfo")]
    _client: ObjectOnly<Client>,
    #[serde(rename = "capabilities")]
    _capabilities: ObjectOnly<Empty>,
}

#[derive(Deserialize)]
struct Client {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "version")]
    _version: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Empty {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Welcome {
    protocol_version: &'static str,
    server_info: Server,
    capabilities: Capabilities,
}

#[derive(Serialize)]
struct Server {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct Capabilities {
    tools: Empty,
}

impl Initialize {
    pub(super) fn negotiate(self) -> Welcome {
        const LATEST: &str = "2025-11-25";
        let protocol_version = ["2025-06-18", "2025-03-26", "2024-11-05"]
            .into_iter()
            .find(|version| *version == self.protocol_version)
            .unwrap_or(LATEST);
        Welcome {
            protocol_version,
            server_info: Server {
                name: "vibe",
                version: env!("CARGO_PKG_VERSION"),
            },
            capabilities: Capabilities { tools: Empty {} },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Call {
    pub name: String,
    #[serde(default = "no_arguments")]
    pub arguments: ObjectOnly<Arguments>,
}

fn no_arguments() -> ObjectOnly<Arguments> {
    ObjectOnly(Arguments::default())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct Reply<'a> {
    jsonrpc: Version,
    id: Option<Id>,
    #[serde(flatten)]
    body: Body<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Body<'a> {
    Result(Answer<'a>),
    Error(Problem),
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Answer<'a> {
    Initialized(Welcome),
    Pong(Empty),
    List { tools: &'a [Tool] },
    Call(Output),
}

#[derive(Serialize)]
struct Problem {
    code: i32,
    message: &'static str,
}

pub(super) enum Fault {
    Parse,
    Invalid,
    Method,
    Params,
    NotReady,
}

impl<'a> Reply<'a> {
    pub(super) fn new(id: Option<Id>, answer: Result<Answer<'a>, Fault>) -> Self {
        let body = match answer {
            Ok(result) => Body::Result(result),
            Err(fault) => {
                let (code, message) = match fault {
                    Fault::Parse => (-32700, "Parse error"),
                    Fault::Invalid => (-32600, "Invalid Request"),
                    Fault::Method => (-32601, "Method not found"),
                    Fault::Params => (-32602, "Invalid params"),
                    Fault::NotReady => (-32002, "Server not initialized"),
                };
                Body::Error(Problem { code, message })
            }
        };
        Self {
            jsonrpc: Version::Two,
            id,
            body,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Output {
    content: [Content; 1],
    is_error: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content {
    Text { text: String },
}

impl Output {
    pub(super) fn command(text: String, code: i32) -> Self {
        Self {
            content: [Content::Text { text }],
            is_error: code != 0,
        }
    }

    pub(super) fn usage(message: &str) -> Self {
        Self::ending(Ending::new(Exit::Usage, "usage", message.to_owned()))
    }

    pub(super) fn failure(message: &str) -> Self {
        Self::ending(Ending::new(Exit::Failed, "failed", message.to_owned()))
    }

    fn ending(ending: Ending) -> Self {
        let (code, done) = ending.printed();
        Self::command(done.json.compact(), i32::from(code))
    }
}

pub(super) fn request(line: &[u8]) -> Result<Request, Fault> {
    open::read(line).map_err(|_| {
        if open::whole_json(line).is_ok() {
            Fault::Invalid
        } else {
            Fault::Parse
        }
    })
}
