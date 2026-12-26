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

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::application_name::ApplicationName;
use crate::hidden::{Hidden, HiddenKey, HiddenText};
use crate::user::UserId;

/// The length of each of the two keys, in bytes.
const KEY_LENGTH: usize = 32;

/// The most exclusive key admissions one own database may hold waiting at
/// once. Read admissions wait behind them without joining this bound.
const MAX_EXCLUSIVE_WAITERS: usize = 64;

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
/// pool and its migrations. Admission permits, not a lock held across an
/// await, allow reads while a rotation waits for them and an exclusive
/// owner afterwards (ADR 0051). No key is copied: a lease holds an `Arc` of
/// the current pair.
#[derive(Debug)]
pub struct IdentityKeys {
    state: Mutex<KeysState>,
    changed: watch::Sender<u64>,
}

impl Default for IdentityKeys {
    fn default() -> Self {
        let (changed, _) = watch::channel(0_u64);
        Self {
            state: Mutex::new(KeysState::default()),
            changed,
        }
    }
}

impl IdentityKeys {
    /// No keys read or rotated yet in this program's run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the held keys may be behind a rotation whose outcome is not
    /// known yet.
    pub fn is_stale(&self) -> bool {
        self.state.lock().freshness == Freshness::Stale
    }

    /// Whether a current key pair is held and not stale.
    pub fn has_fresh_keys(&self) -> bool {
        let state = self.state.lock();
        state.current.is_some() && state.freshness == Freshness::Fresh
    }

    /// Whether a previous audit drain stopped with unemitted rotation rows
    /// still to deliver.
    pub fn has_pending_audit(&self) -> bool {
        self.state.lock().audit == AuditMore::More
    }

    /// An `Arc` snapshot of the transaction keys of the open read-only
    /// transactions registered with the host, to carry into the retired
    /// pair of a rotation. At most 80 are registered for one own database:
    /// at most 16 explicit transactions across the program
    /// (`gateway::accounting::TRANSACTIONS_AT_ONCE`) and at most 64 history
    /// reads from one Application's operations share. Each entry is
    /// removed when its transaction ends, closes or is dropped; only the
    /// reference count is copied into the snapshot, not the key text.
    pub fn read_transactions(&self) -> Vec<Arc<str>> {
        self.state
            .lock()
            .read_only_transactions
            .iter()
            .map(Arc::clone)
            .collect()
    }

    /// Registers a read-only transaction's key until the returned token is
    /// dropped at the end of that transaction. At most 80 keys are held for
    /// one own database (16 explicit transactions plus 64 history reads);
    /// the set stores one shared `Arc<str>` per registration and this path
    /// copies no text bytes.
    pub fn register_read_transaction(self: &Arc<Self>, transaction: String) -> ReadTransaction {
        let transaction: Arc<str> = Arc::from(transaction);
        {
            let mut state = self.state.lock();
            state
                .read_only_transactions
                .insert(Arc::clone(&transaction));
            self.notify_locked();
        }
        ReadTransaction {
            keys: Arc::clone(self),
            transaction,
        }
    }

    /// A read admission: waits while an exclusive owner holds the gate or
    /// another exclusive owner is waiting, then takes one `Arc` of the
    /// current pair and holds a reader count until the lease is dropped.
    /// Cancelling a wait leaves no state changed.
    pub async fn read_lease(
        self: &Arc<Self>,
        deadline: Instant,
    ) -> Result<IdentityKeyLease, LeaseError> {
        loop {
            let mut changed = {
                let mut state = self.state.lock();
                let blocked = state.gate == Gate::Exclusive || !state.exclusive_waiters.is_empty();
                if !blocked {
                    if state.freshness == Freshness::Stale {
                        return Err(LeaseError::Stale);
                    }
                    let Some(current) = state.current.as_ref() else {
                        return Err(LeaseError::Unavailable);
                    };
                    let current = Arc::clone(current);
                    state.readers = state.readers.saturating_add(1);
                    return Ok(IdentityKeyLease {
                        keys: Arc::clone(self),
                        state: current,
                    });
                }
                self.changed.subscribe()
            };
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(LeaseError::Unavailable),
                Err(_) => return Err(LeaseError::TimedOut),
            }
        }
    }

    /// An exclusive admission: waits in FIFO order for all read leases and
    /// any earlier exclusive owner to finish. While it waits, new read
    /// leases wait too, so it cannot be starved. At most
    /// [`MAX_EXCLUSIVE_WAITERS`] exclusive admissions wait per own database;
    /// one past that is refused at once without changing any state.
    /// Dropping the owner releases the gate and wakes waiters; it never
    /// clears `stale`.
    pub async fn exclusive(
        self: &Arc<Self>,
        deadline: Instant,
    ) -> Result<ExclusiveKeys, LeaseError> {
        let id = {
            let mut state = self.state.lock();
            if state.exclusive_waiters.len() >= MAX_EXCLUSIVE_WAITERS {
                return Err(LeaseError::Busy);
            }
            let id = state.next_waiter;
            state.next_waiter = state.next_waiter.wrapping_add(1);
            state.exclusive_waiters.push_back(id);
            self.notify_locked();
            id
        };
        let mut pending = PendingExclusive {
            keys: Arc::clone(self),
            id: Some(id),
        };
        loop {
            let mut changed = {
                let mut state = self.state.lock();
                if state.gate == Gate::Open
                    && state.readers == 0
                    && state.exclusive_waiters.front() == Some(&id)
                {
                    state.exclusive_waiters.pop_front();
                    state.gate = Gate::Exclusive;
                    pending.id = None;
                    self.notify_locked();
                    drop(state);
                    return Ok(ExclusiveKeys {
                        keys: Arc::clone(self),
                    });
                }
                self.changed.subscribe()
            };
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(LeaseError::Unavailable),
                Err(_) => return Err(LeaseError::TimedOut),
            }
        }
    }

    /// Wakes waiters after a state change; called while the state lock is
    /// held so no subscription can miss it.
    fn notify_locked(&self) {
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

/// One short-locked state of [`IdentityKeys`]. No lock is held across an
/// await; waiters subscribe under the lock and wait on the watch channel.
#[derive(Debug, Default)]
struct KeysState {
    current: Option<Arc<IdentityKeyState>>,
    freshness: Freshness,
    readers: usize,
    gate: Gate,
    exclusive_waiters: VecDeque<u64>,
    next_waiter: u64,
    read_only_transactions: BTreeSet<Arc<str>>,
    audit: AuditMore,
}

impl KeysState {
    fn release_reader(&mut self) {
        self.readers = self.readers.saturating_sub(1);
    }

    fn release_gate(&mut self) {
        self.gate = Gate::Open;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Freshness {
    #[default]
    Fresh,
    Stale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Gate {
    #[default]
    Open,
    Exclusive,
}

/// A waiting exclusive admission's place in the FIFO queue; dropping it
/// before acquisition removes the place and wakes the queue.
struct PendingExclusive {
    keys: Arc<IdentityKeys>,
    id: Option<u64>,
}

impl Drop for PendingExclusive {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let mut state = self.keys.state.lock();
        if let Some(position) = state
            .exclusive_waiters
            .iter()
            .position(|waiting| *waiting == id)
        {
            state.exclusive_waiters.remove(position);
            self.keys.notify_locked();
        }
    }
}

/// A held read admission. While it lives, no exclusive owner can acquire;
/// dropping it releases the reader count and wakes an exclusive waiter.
pub struct IdentityKeyLease {
    keys: Arc<IdentityKeys>,
    state: Arc<IdentityKeyState>,
}

impl IdentityKeyLease {
    /// The key pair this admission may use.
    pub fn key(&self) -> &IdentityKey {
        self.state.key()
    }

    /// The generation this admission's pair was made at.
    pub fn generation(&self) -> u64 {
        self.state.generation()
    }
}

impl Drop for IdentityKeyLease {
    fn drop(&mut self) {
        let mut state = self.keys.state.lock();
        state.release_reader();
        self.keys.notify_locked();
    }
}

/// A held exclusive admission. It gates all reads until dropped; `mark_stale`
/// records that a rotation may have changed the database, and `publish`
/// makes a new pair fresh. Its drop only releases the gate.
pub struct ExclusiveKeys {
    keys: Arc<IdentityKeys>,
}

impl ExclusiveKeys {
    /// Marks the shared keys stale before any database work.
    pub fn mark_stale(&self) {
        let mut state = self.keys.state.lock();
        state.freshness = Freshness::Stale;
        self.keys.notify_locked();
    }

    /// Publishes a new current pair, marks the shared keys fresh and records
    /// whether a later turn still has rotation audits to drain.
    pub fn publish(&self, state: IdentityKeyState, audit: AuditMore) {
        let mut held = self.keys.state.lock();
        held.current = Some(Arc::new(state));
        held.freshness = Freshness::Fresh;
        held.audit = audit;
        self.keys.notify_locked();
    }
}

/// Whether a drain turn stopped with more rotation audits left for a later
/// turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuditMore {
    #[default]
    Done,
    More,
}

impl Drop for ExclusiveKeys {
    fn drop(&mut self) {
        let mut state = self.keys.state.lock();
        state.release_gate();
        self.keys.notify_locked();
    }
}

/// A read-only transaction's registration in [`IdentityKeys`], removed when
/// the transaction ends or the held connection is dropped.
pub struct ReadTransaction {
    keys: Arc<IdentityKeys>,
    transaction: Arc<str>,
}

impl Drop for ReadTransaction {
    fn drop(&mut self) {
        let mut state = self.keys.state.lock();
        state
            .read_only_transactions
            .remove(self.transaction.as_ref());
        self.keys.notify_locked();
    }
}

/// Why an admission could not be had within its deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LeaseError {
    /// The held keys are stale and need reconciliation before use.
    #[error("the own database's keys are stale")]
    Stale,
    /// No current key pair is held.
    #[error("the own database's keys are not known")]
    Unavailable,
    /// The deadline passed while waiting for the gate.
    #[error("the own database's keys were not free in time")]
    TimedOut,
    /// The queue of waiting exclusive admissions is full.
    #[error("too many exclusive key admissions are waiting")]
    Busy,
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

    /// The expression the test above runs is the schema's, and each
    /// verification call looks up the transaction key once: `vm.attached()`
    /// computes it into a call-local `v_key` and uses that for every hash
    /// and retired-key comparison, while `vm.rewrite_who()` keeps its own
    /// rewrite expression.
    #[test]
    fn the_schema_writes_the_expression_the_sql_test_runs() {
        let schema = include_str!("../own_db_schema.sql");
        let function_body = move |declaration: &str| -> &'static str {
            let start = schema
                .find(declaration)
                .unwrap_or_else(|| panic!("the schema has no declaration {declaration:?}"));
            let rest = &schema[start + declaration.len()..];
            let body_start = rest
                .find("AS $f$")
                .unwrap_or_else(|| panic!("{declaration} has no AS $f$ body"));
            let body = &rest[body_start + "AS $f$".len()..];
            let body_end = body
                .find("$f$;")
                .unwrap_or_else(|| panic!("{declaration} has no closing $f$;"));
            &body[..body_end]
        };
        let squeezed = |text: &str| -> String { text.split_whitespace().collect() };
        let expression = |domain: &str, key: &str, who: &str| {
            format!(
                "pg_catalog.encode(pg_catalog.sha256(v_k2 || pg_catalog.sha256(v_k1 || pg_catalog.convert_to('{domain}' || pg_catalog.chr(10) || {key} || pg_catalog.chr(10) || {who}, 'UTF8'))), 'hex')"
            )
        };

        let attached = function_body("CREATE OR REPLACE FUNCTION vm.attached() RETURNS jsonb");
        let declare_start = attached
            .find("DECLARE")
            .unwrap_or_else(|| panic!("vm.attached() has no DECLARE block:\n{attached}"));
        let begin_at = attached[declare_start..]
            .find("BEGIN")
            .map(|at| declare_start + at)
            .unwrap_or_else(|| panic!("vm.attached() has no BEGIN after DECLARE:\n{attached}"));
        let declarations = squeezed(&attached[declare_start..begin_at]);
        let declares_v_key = declarations
            .split(';')
            .any(|declaration| declaration == "v_keytext");
        assert!(
            declares_v_key,
            "One transaction-key lookup per verification call: vm.attached() must declare the call-local `v_key text;` in DECLARE, got {declarations:?}:\n{attached}"
        );

        let squeezed_attached = squeezed(attached);
        let calls = squeezed_attached.matches("vm.transaction_key()").count();
        assert_eq!(
            calls, 1,
            "One transaction-key lookup per verification call: vm.attached() must call vm.transaction_key() exactly once, found {calls}:\n{attached}"
        );
        let assignment = "v_key:=vm.transaction_key();";
        let assignment_at = squeezed_attached.find(assignment).unwrap_or_else(|| panic!(
            "One transaction-key lookup per verification call: vm.attached() must assign `v_key := vm.transaction_key();`:\n{attached}"
        ));
        assert_eq!(
            squeezed_attached.matches("v_key:=").count(),
            1,
            "One transaction-key lookup per verification call: vm.attached() must assign v_key once:\n{attached}"
        );
        let call_at = squeezed_attached
            .find("vm.transaction_key()")
            .unwrap_or_else(|| panic!("the sole call disappeared:\n{attached}"));
        assert_eq!(
            call_at,
            assignment_at + "v_key:=".len(),
            "One transaction-key lookup per verification call: the sole vm.transaction_key() call in vm.attached() must be the right-hand side of `v_key := vm.transaction_key();`:\n{attached}"
        );
        let attached_hash = squeezed(&expression("vm.ctx v1", "v_key", "v_identity"));
        assert!(
            squeezed_attached.contains(&attached_hash),
            "One transaction-key lookup per verification call: vm.attached()'s tag formula must use the call-local v_key, expected `{attached_hash}` in:\n{attached}"
        );
        assert!(
            squeezed_attached.contains("v_key=ANY(h.read_only_transactions)"),
            "One transaction-key lookup per verification call: vm.attached()'s read-only retired-key membership must use `v_key = ANY(h.read_only_transactions)`:\n{attached}"
        );
        let retained_hash_uses = squeezed_attached
            .matches("||v_key||pg_catalog.chr(10)||v_identity")
            .count();
        assert!(
            retained_hash_uses >= 3,
            "One transaction-key lookup per verification call: vm.attached() must use v_key in the current and both retained-key tag hashes (found {retained_hash_uses} uses):\n{attached}"
        );

        let rewrite_who =
            function_body("CREATE OR REPLACE FUNCTION vm.rewrite_who(p_token text) RETURNS jsonb");
        let squeezed_rewrite = squeezed(rewrite_who);
        let rewrite_hash = squeezed(&expression(
            "vm.rewrite v1",
            "vm.transaction_key()",
            "v_who",
        ));
        assert!(
            squeezed_rewrite.contains(&rewrite_hash),
            "vm.rewrite_who() must keep the rewrite tag formula with vm.transaction_key() and v_who, expected `{rewrite_hash}` in:\n{rewrite_who}"
        );
        assert!(
            !squeezed_rewrite.contains("v_key"),
            "vm.rewrite_who() must keep using vm.transaction_key() itself, not vm.attached()'s v_key:\n{rewrite_who}"
        );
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
