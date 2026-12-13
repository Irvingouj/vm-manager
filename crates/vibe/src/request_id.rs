//! The id that hosts assigns to each request.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vibe_protocol::identifier::{InvalidId, check_id};

use crate::random::{self, NoRandomness};

/// Shared by the request's record, Ingress and the Operation log.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct RequestId(Arc<str>);

impl TryFrom<String> for RequestId {
    type Error = InvalidId;

    fn try_from(text: String) -> Result<Self, InvalidId> {
        check_id(&text)?;
        Ok(Self(text.into()))
    }
}

impl RequestId {
    pub(crate) fn fresh() -> Result<Self, NoRandomness> {
        Ok(Self(random::uuid()?.to_string().into()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn shared(&self) -> Arc<str> {
        Arc::clone(&self.0)
    }
}
