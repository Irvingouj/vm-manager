//! A list's cursor (blackbox/CONTRACT.md, "Storage: Through the raw
//! interface", `list`): where the next page starts, sealed with a key the
//! platform database keeps (so that a cursor outlives a restart), bound to
//! the Resource, the prefix and the delimiter it was answered for. A cursor
//! made by hand, changed, or given back with another Resource, prefix or
//! delimiter does not open, and the list is `malformed`.
//!
//! Form: `<base64url of the position>.<base64url of its HMAC-SHA256>`, at
//! most [`CURSOR_BYTES`]. The position is the last key or folder answered,
//! which the Application was given already.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;

use super::key::{KEY_BYTES, SEGMENT_BYTES};
use super::{Delimiter, Kind, Position};
use crate::platform_db::{DbError, PlatformDatabase};

/// The longest position: the last name a list passed, which may be a name
/// on the disk that is no key (a folder too long to hold one is passed
/// whole): a folder's keys (less than [`KEY_BYTES`]), a name and a `/`.
const POSITION_BYTES: usize = KEY_BYTES + SEGMENT_BYTES + 1;

/// The most bytes of a cursor: a position of [`POSITION_BYTES`] and its
/// flag (1,281 bytes) is 1,708 characters, its seal 43, and the dot.
pub const CURSOR_BYTES: usize = 2048;

/// Seals and opens cursors. Its `Debug` shows nothing of its key (ring's
/// `hmac::Key` prints its algorithm only; a test holds it).
#[derive(Debug)]
pub struct Sealer {
    key: hmac::Key,
}

/// Distinct signing domains keep even a malformed Resource name from
/// replaying a private cursor. Existing shared cursors retain their encoding.
#[derive(Clone, Copy)]
pub(crate) enum Binding<'a> {
    Shared(&'a str),
    Private(&'a super::directory::Namespace),
}

impl<'a> From<&'a str> for Binding<'a> {
    fn from(name: &'a str) -> Self {
        Self::Shared(name)
    }
}

impl Sealer {
    pub fn new(key: &[u8]) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, key),
        }
    }

    /// What seals Storage lists' cursors, made from the key the platform
    /// database keeps (step 17). Its bytes are read into the sealer and
    /// dropped: they are held nowhere else and never printed.
    pub async fn from_database(database: &PlatformDatabase) -> Result<Self, DbError> {
        database
            .pool()
            .run(async |client: &mut crate::platform_db::Client| {
                let row = client
                    .query_one("SELECT key FROM storage_cursor_key", &[])
                    .await?;
                row.try_get::<_, &[u8]>("key")
                    .map(Self::new)
                    .map_err(DbError::from)
            })
            .await
    }

    /// The installation's durable identity for its private Storage root
    /// marker: HMAC-SHA256 of a fixed domain under the durable cursor
    /// key, as 64 lower-case hex digits. It names the installation rather
    /// than a path, device or inode, so a restored copy matches. The key
    /// itself is never printed.
    pub(crate) fn private_storage_identity(&self) -> super::PrivateInstallationId {
        let tag = hmac::sign(&self.key, b"vibe private storage root 1\0");
        super::PrivateInstallationId::of_tag(tag.as_ref())
    }

    /// The cursor of `position` for a list of `resource` with `prefix` and
    /// `delimiter`.
    pub(crate) fn seal<'a>(
        &self,
        resource: impl Into<Binding<'a>>,
        prefix: &str,
        delimiter: Delimiter,
        position: &Position,
    ) -> String {
        let payload = payload(position);
        let tag = hmac::sign(
            &self.key,
            &signed(resource.into(), prefix, delimiter, &payload),
        );
        let mut cursor = URL_SAFE_NO_PAD.encode(&payload);
        cursor.push('.');
        cursor.push_str(&URL_SAFE_NO_PAD.encode(tag.as_ref()));
        cursor
    }

    /// The position `cursor` holds, if this program sealed it for a list
    /// of `resource` with `prefix` and `delimiter`.
    pub(crate) fn open(
        &self,
        resource: Binding<'_>,
        prefix: &str,
        delimiter: Delimiter,
        cursor: &str,
    ) -> Option<Position> {
        if cursor.len() > CURSOR_BYTES {
            return None;
        }
        let (payload, tag) = cursor.split_once('.')?;
        let payload = URL_SAFE_NO_PAD.decode(payload).ok()?;
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        hmac::verify(
            &self.key,
            &signed(resource, prefix, delimiter, &payload),
            &tag,
        )
        .ok()?;
        let (flag, last) = payload.split_first()?;
        if last.len() > POSITION_BYTES {
            return None;
        }
        let last = String::from_utf8(last.to_vec()).ok()?;
        Some(Position {
            last,
            kind: if *flag == 1 { Kind::Folder } else { Kind::File },
        })
    }
}

/// A position as bytes: one byte, 1 for a folder, then the key.
fn payload(position: &Position) -> Vec<u8> {
    let mut payload = Vec::with_capacity(position.last.len() + 1);
    payload.push(u8::from(position.kind == Kind::Folder));
    payload.extend_from_slice(position.last.as_bytes());
    payload
}

/// What is signed: each part with its length, so that no two lists'
/// parts read the same.
fn signed(binding: Binding<'_>, prefix: &str, delimiter: Delimiter, payload: &[u8]) -> Vec<u8> {
    let (domain, resource) = match binding {
        Binding::Shared(name) => (b"vibe storage cursor 1\0".as_slice(), name),
        Binding::Private(namespace) => (b"vibe private cursor 1\0".as_slice(), namespace.as_str()),
    };
    let mut signed = Vec::with_capacity(32 + resource.len() + prefix.len() + payload.len());
    signed.extend_from_slice(domain);
    for part in [resource.as_bytes(), prefix.as_bytes(), payload] {
        let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
        signed.extend_from_slice(&len.to_be_bytes());
        signed.extend_from_slice(part);
    }
    signed.push(u8::from(delimiter == Delimiter::Slash));
    signed
}

#[cfg(test)]
mod tests {
    use super::Sealer;

    #[test]
    fn a_sealer_shows_nothing_of_its_key() {
        let shown = format!("{:?}", Sealer::new(b"a-very-distinctive-key-of-32-bytes"));
        assert!(!shown.contains("distinctive"), "{shown}");
        assert!(!shown.contains("97, 45"), "{shown}");
    }
}
