//! The identity the host attaches in an Application's own database
//! (blackbox/CONTRACT.md, "Identity and Change history in the own
//! database"), the host's half: what the functions of the platform's
//! schema `vm` (crate::own_db, `own_db_schema.sql`) verify.
//!
//! Each own database has its own two keys, made inside it and kept in a
//! table of `vm` that only the platform's role of the database can read;
//! the host reads them once over that role's connection (a result, which
//! Postgres does not log) and holds them in an [`IdentityKey`], which never prints. The keys
//! never travel to Postgres in a statement or a parameter.
//!
//! Per transaction the host asks the database for the transaction's key
//! (`vm.transaction_key()`: backend, top-level xid8 or read-only virtual
//! transaction id, and transaction start time),
//! and sets `vm.ctx` to the tag of the identity bound to that key, followed
//! by the identity itself. What the log can show of it, sent again in any
//! other transaction, has the wrong tag there.

use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::application_name::ApplicationName;
use crate::hidden::{Hidden, HiddenKey, HiddenText};
use crate::user::UserId;

/// The length of each of the two keys, in bytes.
const KEY_LENGTH: usize = 32;

words! {
    /// Who acts, as the identity names it (`vm.ctx`'s `actor`) and, for the
    /// first two, as the label does (`vm.actor`): the User of the request,
    /// the Application itself, a migration of a Version, or the platform
    /// recording a migration (blackbox/CONTRACT.md, "Identity and Change
    /// history in the own database").
    LabelActor {
        User => "user",
        Application => "application",
        Migration => "migration",
        Platform => "platform",
    }
}

impl From<authz::Actor> for LabelActor {
    fn from(actor: authz::Actor) -> Self {
        match actor {
            authz::Actor::User => Self::User,
            authz::Actor::Application => Self::Application,
        }
    }
}

/// An own database's two keys. No `Display`; its `Debug` shows nothing of
/// them ([`HiddenKey`]).
#[derive(Debug)]
pub struct IdentityKey {
    k1: HiddenKey<KEY_LENGTH>,
    k2: HiddenKey<KEY_LENGTH>,
}

impl IdentityKey {
    /// The keys as read from `vm.keys`; `None` unless each is 32 bytes.
    pub fn from_parts(k1: &[u8], k2: &[u8]) -> Option<Self> {
        Some(Self {
            k1: Hidden::new(k1.try_into().ok()?),
            k2: Hidden::new(k2.try_into().ok()?),
        })
    }

    /// The value of `vm.ctx` that attaches `identity` (from [`identity`])
    /// to the transaction whose key is `transaction_key`: the 64 hex digits
    /// of `sha256(k2 || sha256(k1 || "vm.ctx v1\n" || transaction_key ||
    /// "\n" || identity))`, then `identity`. `vm.attached()` computes the
    /// same.
    pub fn attach(&self, transaction_key: &str, identity: &str) -> String {
        let mut ctx = self.tag(b"vm.ctx v1\n", transaction_key, identity);
        ctx.push_str(identity);
        ctx
    }

    /// What lets the host's statements during a migration keep the rows a
    /// rewrite reads, and record them, under `identity` (from [`identity`])
    /// in the transaction whose key is `transaction_key`
    /// (blackbox/CONTRACT.md, "A rewrite records each row it changed"):
    /// the 64 hex digits of `sha256(k2 || sha256(k1 || "vm.rewrite v1\n" ||
    /// transaction_key || "\n" || identity))`, then `identity`.
    /// `vm.rewrite_who` computes the same. Unlike the value of `vm.ctx`,
    /// which the migration's code can read, it is only ever a parameter of
    /// the host's own statements.
    pub fn rewrite_token(&self, transaction_key: &str, identity: &str) -> RewriteToken {
        let mut token = self.tag(b"vm.rewrite v1\n", transaction_key, identity);
        token.push_str(identity);
        RewriteToken(HiddenText::new(token))
    }

    /// The tag, the one place the keys are used: the 64 hex digits of
    /// `sha256(k2 || sha256(k1 || domain || transaction_key || "\n" ||
    /// identity))`. The schema writes the same in SQL, once for each
    /// domain, and a format change needs a decision record; a test holds the
    /// two equal against a real Postgres.
    fn tag(&self, domain: &[u8], transaction_key: &str, identity: &str) -> String {
        let inner = Sha256::new()
            .chain_update(self.k1.expose())
            .chain_update(domain)
            .chain_update(transaction_key.as_bytes())
            .chain_update(b"\n")
            .chain_update(identity.as_bytes())
            .finalize();
        let tag = Sha256::new()
            .chain_update(self.k2.expose())
            .chain_update(inner)
            .finalize();
        crate::hex::encode(&tag)
    }
}

/// The current key pair and generation of one own database, as the host
/// holds them in memory. No `Display`; its `Debug` shows nothing of the keys.
#[derive(Debug)]
pub struct IdentityKeyState {
    key: IdentityKey,
    generation: u64,
}

impl IdentityKeyState {
    /// The pair read from, or made by a rotation in, `vm.keys`.
    pub fn new(key: IdentityKey, generation: u64) -> Self {
        Self { key, generation }
    }

    /// The key pair operations attach with.
    pub fn key(&self) -> &IdentityKey {
        &self.key
    }

    /// The generation the pair was made at.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// One own database's current keys and generation, shared by its runtime
/// pool and its migrations. A read side is held while a key is used through
/// the `BEGIN` or operation it attaches; a rotation takes the write side,
/// changes the own database's keys and then publishes the new state
/// (ADR 0051).
#[derive(Debug, Default)]
pub struct IdentityKeys {
    current: RwLock<Option<IdentityKeyState>>,
    /// Whether a rotation whose answer was lost or failed after it was sent
    /// may have changed `vm.keys` without the held state being updated; a
    /// stale state is reconciled before any new own-database work uses it.
    stale: AtomicBool,
}

impl IdentityKeys {
    /// No keys read or rotated yet in this program's run.
    pub fn new() -> Self {
        Self::default()
    }

    /// The read side: waits while a rotation holds the write side.
    pub async fn read(&self) -> RwLockReadGuard<'_, Option<IdentityKeyState>> {
        self.current.read().await
    }

    /// The write side: held by a rotation while it changes the own database
    /// and publishes the new pair and generation.
    pub async fn write(&self) -> RwLockWriteGuard<'_, Option<IdentityKeyState>> {
        self.current.write().await
    }

    /// Whether the held keys may be behind a rotation whose outcome is not
    /// known yet.
    pub fn is_stale(&self) -> bool {
        self.stale.load(Ordering::Acquire)
    }

    /// Marks the held keys as possibly behind a rotation (called before a
    /// failed or timed-out rotation releases the write side).
    pub fn mark_stale(&self) {
        self.stale.store(true, Ordering::Release);
    }

    /// Marks the held keys as reconciled with `vm.keys`.
    pub fn mark_fresh(&self) {
        self.stale.store(false, Ordering::Release);
    }
}

/// From [`IdentityKey::rewrite_token`]. No `Display`; its `Debug` shows
/// nothing of it.
#[derive(Debug)]
pub struct RewriteToken(HiddenText);

impl RewriteToken {
    /// The token, to be sent as a parameter: never in a statement's text,
    /// which code running in the statement could read
    /// (`current_query()`), never in a log or a message.
    pub fn as_parameter(&self) -> &str {
        self.0.as_str()
    }
}

/// Who a transaction is for, as `vm.ctx` carries it: a JSON object with
/// `user_id`, `application`, `actor`, `request` and `migration`, in ASCII
/// only (every other character escaped), so that its bytes are the same
/// whatever the own database's encoding.
pub fn identity(
    user_id: &UserId,
    application: &ApplicationName,
    actor: LabelActor,
    request: Option<&str>,
    migration: Option<&str>,
) -> Result<String, IdentityUnwritten> {
    let who = Who {
        actor,
        application,
        migration,
        request,
        user_id,
    };
    Ok(ascii_only(&serde_json::to_string(&who)?))
}

/// The identity could not be written as JSON (it holds text members only, so
/// not expected): the operation is not attached to one and is not sent.
#[derive(Debug, thiserror::Error)]
pub enum IdentityUnwritten {
    #[error("the identity could not be written as JSON ({0})")]
    NotWritten(#[from] serde_json::Error),
}

/// `json` with every character outside ASCII written as JSON's `\uXXXX`
/// (a pair of them past the Basic Multilingual Plane). Only valid inside
/// strings, which is where serde_json leaves such characters.
fn ascii_only(json: &str) -> String {
    if json.is_ascii() {
        return json.to_owned();
    }
    let mut out = String::with_capacity(json.len().saturating_add(16));
    let mut units = [0_u16; 2];
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut units).iter() {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// The JSON of [`identity`], its members in byte order.
#[derive(serde::Serialize)]
struct Who<'a> {
    actor: LabelActor,
    application: &'a ApplicationName,
    migration: Option<&'a str>,
    request: Option<&'a str>,
    user_id: &'a UserId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_never_prints() {
        let key = IdentityKey::from_parts(&[7; 32], &[9; 32]).unwrap();
        assert!(!format!("{key:?}").contains('7') && format!("{key:?}").contains("<hidden>"));
        assert!(IdentityKey::from_parts(&[7; 31], &[9; 32]).is_none());
    }

    #[test]
    fn the_tag_is_bound_to_the_transaction_and_the_identity() {
        let key = IdentityKey::from_parts(&[1; 32], &[2; 32]).unwrap();
        let who = identity(
            &"alice".into(),
            &"board".into(),
            LabelActor::User,
            Some("r1"),
            None,
        )
        .expect("written");
        let ctx = key.attach("10/1/5", &who);
        assert_eq!(ctx.len(), 64 + who.len());
        assert!(ctx.ends_with(&who));
        assert_ne!(ctx, key.attach("10/2/5", &who));
        let other = IdentityKey::from_parts(&[1; 32], &[3; 32]).unwrap();
        assert_ne!(ctx, other.attach("10/1/5", &who));
    }

    #[test]
    fn a_rewrite_token_is_not_the_attached_identity_and_never_prints() {
        let key = IdentityKey::from_parts(&[1; 32], &[2; 32]).unwrap();
        let who = identity(
            &"alice".into(),
            &"board".into(),
            LabelActor::Migration,
            None,
            Some("0001_x"),
        )
        .expect("written");
        let token = key.rewrite_token("10/1/5", &who);
        assert_eq!(format!("{token:?}"), "RewriteToken(<hidden>)");
        assert!(token.as_parameter().ends_with(&who));
        assert_ne!(token.as_parameter(), key.attach("10/1/5", &who));
        assert_ne!(
            token.as_parameter(),
            key.rewrite_token("10/2/5", &who).as_parameter()
        );
    }

    /// The tag SQL computes, with the expression the schema's
    /// `vm.attached()` and `vm.rewrite_who()` write (their text is held in
    /// the schema by the test below), for these keys, domain, transaction
    /// key and identity.
    async fn tag_in_sql(k1: [u8; 32], k2: [u8; 32], domain: &str, key: &str, who: &str) -> String {
        use crate::platform_db::testing::{fresh_address, limits};
        use crate::platform_db::{DbError, PlatformDatabase};
        let database = PlatformDatabase::connect(&fresh_address(), &limits())
            .await
            .unwrap();
        let (domain, key, who) = (domain.to_owned(), key.to_owned(), who.to_owned());
        database
            .pool()
            .run(async move |client: &mut crate::platform_db::Client| {
                let row = client
                    .query_one(
                        "SELECT pg_catalog.encode(pg_catalog.sha256($1::bytea || pg_catalog.sha256($2::bytea || pg_catalog.convert_to(\
                         $3::text || pg_catalog.chr(10) || $4::text || pg_catalog.chr(10) || $5::text, 'UTF8'))), 'hex') AS tag",
                        &[&k2.to_vec(), &k1.to_vec(), &domain, &key, &who],
                    )
                    .await?;
                crate::platform_db::column::<String>(&row, "tag")
                    .map_err(|e| DbError::unexpected(&e.to_string()))
            })
            .await
            .unwrap()
    }

    /// The Rust tag and the SQL tag are one: the first 64 characters of
    /// what `attach` and `rewrite_token` give, against the schema's
    /// expression run by Postgres.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tag_is_the_one_postgres_computes() {
        let (k1, k2) = ([1_u8; 32], [2_u8; 32]);
        let key = IdentityKey::from_parts(&k1, &k2).unwrap();
        for who in [
            identity(
                &"alice".into(),
                &"board".into(),
                LabelActor::User,
                Some("r1"),
                None,
            )
            .unwrap(),
            identity(
                &"zoë 😀".into(),
                &"board".into(),
                LabelActor::Migration,
                None,
                Some("0001_x"),
            )
            .unwrap(),
        ] {
            let attached = key.attach("10/1/5", &who);
            let sql = tag_in_sql(k1, k2, "vm.ctx v1", "10/1/5", &who).await;
            assert_eq!(attached.get(..64), Some(sql.as_str()));
            let token = key.rewrite_token("10/1/5", &who);
            let sql = tag_in_sql(k1, k2, "vm.rewrite v1", "10/1/5", &who).await;
            assert_eq!(token.as_parameter().get(..64), Some(sql.as_str()));
        }
    }

    /// The expression the test above runs is the schema's: both functions
    /// write it, with their own domain word.
    #[test]
    fn the_schema_writes_the_expression_the_sql_test_runs() {
        let schema = include_str!("../own_db_schema.sql");
        let expression = |domain: &str, who: &str| {
            format!(
                "pg_catalog.encode(pg_catalog.sha256(v_k2 || pg_catalog.sha256(v_k1 || pg_catalog.convert_to('{domain}' || pg_catalog.chr(10) || vm.transaction_key() || pg_catalog.chr(10) || {who}, 'UTF8'))), 'hex')"
            )
        };
        for (domain, who) in [("vm.ctx v1", "v_identity"), ("vm.rewrite v1", "v_who")] {
            // Compared without any white space: the schema breaks its lines.
            let squeezed: String = schema.split_whitespace().collect();
            let wanted: String = expression(domain, who).split_whitespace().collect();
            assert!(squeezed.contains(&wanted), "{domain}");
        }
    }

    #[test]
    fn the_identity_is_ascii_json() {
        let who = identity(
            &"zoë 😀".into(),
            &"board".into(),
            LabelActor::Migration,
            None,
            Some("0001_x"),
        )
        .expect("written");
        assert!(who.is_ascii(), "{who}");
        // The actor is written as its word, the bytes it was as text.
        assert!(
            who.starts_with(r#"{"actor":"migration","application":"board""#),
            "{who}"
        );
        for (actor, word) in [
            (LabelActor::User, "user"),
            (LabelActor::Application, "application"),
            (LabelActor::Migration, "migration"),
            (LabelActor::Platform, "platform"),
        ] {
            assert_eq!(actor.word(), word);
            let written = identity(&"a".into(), &"b".into(), actor, None, None).expect("written");
            assert!(
                written.starts_with(&format!(r#"{{"actor":"{word}","#)),
                "{written}"
            );
        }
        assert_eq!(LabelActor::from(authz::Actor::User), LabelActor::User);
        assert_eq!(
            LabelActor::from(authz::Actor::Application),
            LabelActor::Application
        );
        let back: serde_json::Value = serde_json::from_str(&who).unwrap();
        assert_eq!(back["user_id"], "zoë 😀");
        assert_eq!(back["request"], serde_json::Value::Null);
        assert_eq!(back["migration"], "0001_x");
    }
}
