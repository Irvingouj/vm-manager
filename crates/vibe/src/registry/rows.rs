use std::sync::Arc;

use serde::Deserialize;
use tokio_postgres::types::Json;
use tokio_postgres::{GenericClient, Row};

use crate::open::{ObjectOnly, Open};

use crate::own_db::Recorded;
use crate::platform_db::{DbError, FromRow, all, column, rfc3339};

use super::types::ApplicationName;
use super::types::{
    ApplicationRecord, Declared, Disabled, Entry, EntryKind, Kept, List, Lists, Named, Serving,
    StoredDeclaration, VersionRecord,
};
use crate::user::UserId;

/// How an Application is looked up.
#[derive(Clone, Copy)]
pub(super) enum Key<'a> {
    Name(&'a ApplicationName),
    Id(i64),
}

/// The Application by `key`, with both its lists, read on `client` (a
/// transaction's, to see what it changed): two queries.
pub(super) async fn record_of<C: GenericClient>(
    client: &C,
    key: Key<'_>,
) -> Result<Option<ApplicationRecord>, DbError> {
    macro_rules! application_where {
        ($condition:literal) => {
            concat!(
                "SELECT a.id, a.name, a.description, a.serving_version, a.created_by, ",
                rfc3339!("a.created_at"),
                " AS created_at, (SELECT max(v.number) FROM versions v WHERE v.application_id = a.id)
                   AS latest_version, a.lists_generation, ",
                rfc3339!("a.disabled_at"),
                " AS disabled_at, a.disabled_by
                  FROM applications a WHERE ",
                $condition
            )
        };
    }
    let row = match key {
        Key::Name(name) => {
            client
                .query_opt(application_where!("a.name = $1"), &[&name.as_str()])
                .await
        }
        Key::Id(id) => {
            client
                .query_opt(application_where!("a.id = $1"), &[&id])
                .await
        }
    }?;
    let Some(row) = row else { return Ok(None) };
    let id: i64 = column(&row, "id")?;
    let mut record = ApplicationRecord::from_row(&row)?;
    let rows = client
        .query(
            concat!(
                "SELECT e.list, e.kind, e.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, e.added_by, ",
                rfc3339!("e.added_at"),
                " AS added_at FROM application_entries e
                  LEFT JOIN users u ON e.kind = 'user' AND u.id = e.name
                  WHERE e.application_id = $1 ORDER BY e.id"
            ),
            &[&id],
        )
        .await?;
    for row in &rows {
        let ListedEntry { list, entry } = ListedEntry::from_row(row)?;
        if list == List::Contributors {
            record.contributors.push(entry);
        } else {
            record.shared_with.push(entry);
        }
    }
    Ok(Some(record))
}

/// The Application's own columns of [`record_of`]'s first statement; its
/// two lists are empty, [`record_of`] fills them from the second.
impl FromRow for ApplicationRecord {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            generation: column(row, "lists_generation")?,
            name: column(row, "name")?,
            description: column(row, "description")?,
            contributors: Vec::new(),
            shared_with: Vec::new(),
            serving_version: column::<Option<i32>>(row, "serving_version")?
                .map(number_of)
                .transpose()?,
            latest_version: column::<Option<i32>>(row, "latest_version")?
                .map(number_of)
                .transpose()?,
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
            disabled: disabled_of(column(row, "disabled_at")?, column(row, "disabled_by")?),
        })
    }
}

/// A row of `application_entries` with the list it is of (`list`) and the
/// columns of an [`Entry`].
struct ListedEntry {
    list: List,
    entry: Entry,
}

impl FromRow for ListedEntry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            list: column(row, "list")?,
            entry: Entry::from_row(row)?,
        })
    }
}

/// A disable in force from its two columns, both set or both null.
pub(super) fn disabled_of(since: Option<String>, by: Option<String>) -> Option<Disabled> {
    Some(Disabled {
        since: since?,
        by: by?,
    })
}

/// An entry from the columns `kind`, `entry_name`, `person_name` (the
/// person's name), `person_email`, `added_by` and `added_at`.
impl FromRow for Entry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kind: EntryKind = column(row, "kind")?;
        Ok(Self {
            named: Named::of_stored(kind, column(row, "entry_name")?)?,
            name: column(row, "person_name")?,
            email: column(row, "person_email")?,
            added_by: column(row, "added_by")?,
            added_at: column(row, "added_at")?,
        })
    }
}

/// Who the platform knows by an email.
pub(super) enum Person {
    One(UserId),
    Nobody,
    Several,
}

/// The person whose email, as last read at their sign-in, is `email`,
/// letter case ignored (by the index on `lower(email)`); at most two read.
pub(super) async fn person_of<C: GenericClient>(
    client: &C,
    email: &str,
) -> Result<Person, DbError> {
    let rows = client
        .query(
            "SELECT id FROM users WHERE lower(email) = lower($1) ORDER BY id LIMIT 2",
            &[&email],
        )
        .await?;
    Ok(match rows.as_slice() {
        [] => Person::Nobody,
        [one] => Person::One(
            UserId::from_owned(column::<String>(one, "id")?)
                .map_err(|_| DbError::unexpected("a person whose id is no User id"))?,
        ),
        _ => Person::Several,
    })
}

/// The kinds and the names of `entries`, as two arrays for `unnest`.
fn arrays(entries: &[Named]) -> (Vec<EntryKind>, Vec<&str>) {
    entries.iter().map(Named::stored).unzip()
}

/// Removes `entries` (those there) from the list `list` of the Application
/// `id`, in one statement; answers the entries removed, as they were kept,
/// in the order they had been added.
pub(super) async fn removed_from<C: GenericClient>(
    client: &C,
    id: i64,
    list: List,
    entries: &[Named],
) -> Result<Vec<Entry>, DbError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let (kinds, names) = arrays(entries);
    let rows = client
        .query(
            concat!(
                "WITH asked AS (SELECT * FROM unnest($3::text[], $4::text[]) AS t (kind, name)),
                 gone AS (
                    DELETE FROM application_entries e USING asked
                    WHERE e.application_id = $1 AND e.list = $2
                      AND e.kind = asked.kind AND e.name = asked.name
                    RETURNING e.id, e.kind, e.name, e.added_by, e.added_at
                 )
                 SELECT g.kind, g.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, g.added_by, ",
                rfc3339!("g.added_at"),
                " AS added_at FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
                  ORDER BY g.id"
            ),
            &[&id, &list, &kinds, &names],
        )
        .await?;
    all(&rows)
}

/// Adds `entries` (those not there) to the list `list` of the Application
/// `id`, as added by `by`, in one statement and in their order (an entry
/// given twice is added once; one there keeps its row); answers the
/// entries added, in order.
pub(super) async fn added_to<C: GenericClient>(
    client: &C,
    id: i64,
    list: List,
    entries: &[Named],
    by: &str,
) -> Result<Vec<Entry>, DbError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let (kinds, names) = arrays(entries);
    let rows = client
        .query(
            concat!(
                "WITH added AS (
                    INSERT INTO application_entries (application_id, list, kind, name, added_by)
                    SELECT $1, $2, t.kind, t.name, $5
                    FROM unnest($3::text[], $4::text[]) WITH ORDINALITY AS t (kind, name, n)
                    ORDER BY t.n
                    ON CONFLICT (application_id, kind, name, list) DO NOTHING
                    RETURNING id, kind, name, added_by, added_at
                 )
                 SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, a.added_by, ",
                rfc3339!("a.added_at"),
                " AS added_at FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  ORDER BY a.id"
            ),
            &[&id, &list, &kinds, &names, &by],
        )
        .await?;
    all(&rows)
}

impl FromRow for VersionRecord {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            application: column(row, "application")?,
            number: number_of(column(row, "number")?)?,
            declared_access: column::<Json<Open>>(row, "declared_access")?.0,
            git_commit: column(row, "git_commit")?,
            bundle_sha256: column(row, "bundle_sha256")?,
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
            migrations: column::<Json<Open>>(row, "migrations")?.0,
            structures: column::<Json<Open>>(row, "structures")?.0,
        })
    }
}

/// A Version's migrations as stored (`[ { name, sha256 } ]`), read back;
/// none for no Version. An entry that cannot be read reads as an empty name
/// and digest, which no migration has: every list diverges from it rather
/// than skip it.
pub(super) fn recorded_of(stored: Option<Json<StoredMigrations>>) -> Vec<Recorded> {
    stored.map(|Json(stored)| stored.0).unwrap_or_default()
}

/// The `migrations` column, read as [`recorded_of`] says: what is not a
/// list is none, an entry that is not an object or lacks a text reads as
/// empty.
#[derive(Debug)]
pub(super) struct StoredMigrations(Vec<Recorded>);

impl<'de> Deserialize<'de> for StoredMigrations {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Held open once, so that an entry that cannot be read does not fail
        // the others: bounded by the one stored list, read when a row loads.
        let open = Open::deserialize(deserializer)?;
        let entries = open.to::<Vec<Open>>().unwrap_or_default();
        Ok(Self(
            entries
                .iter()
                .map(|entry| {
                    let read = entry
                        .to::<ObjectOnly<StoredMigration>>()
                        .map(|only| only.0)
                        .unwrap_or_default();
                    Recorded {
                        name: read.name,
                        sha256: read.sha256,
                    }
                })
                .collect(),
        ))
    }
}

/// One entry of the `migrations` column: a member that is not text is empty.
#[derive(Default, Deserialize)]
struct StoredMigration {
    #[serde(default, deserialize_with = "text_or_empty")]
    name: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    sha256: String,
}

/// A member's text; empty when it is anything else.
fn text_or_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Open::deserialize(deserializer)?
        .to::<String>()
        .unwrap_or_default())
}

/// The serving Version of an Application as the columns `serving_number`,
/// `serving_bundle` and `serving_declared_access` hold it; `None` when
/// `serving_number` is null (no Version serves, or it was not read).
pub(super) struct StoredServing {
    version: u64,
    bundle: Arc<str>,
    declared: Arc<Declared>,
}

impl StoredServing {
    /// It as the serving Version of the Application `name`.
    pub(super) fn of(self, name: &ApplicationName) -> Serving {
        Serving {
            application: Arc::from(name.as_str()),
            version: self.version,
            bundle: self.bundle,
            declared: self.declared,
        }
    }
}

impl FromRow for Option<StoredServing> {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let Some(number) = column::<Option<i32>>(row, "serving_number")? else {
            return Ok(None);
        };
        let bundle: &str = column(row, "serving_bundle")?;
        Ok(Some(StoredServing {
            version: number_of(number)?,
            bundle: Arc::from(bundle),
            declared: Arc::new(
                column::<Json<StoredDeclaration>>(row, "serving_declared_access")?
                    .0
                    .levels(),
            ),
        }))
    }
}

/// What `lists_generation`, `serving_*`, `disabled` and `disabled_generation`
/// say of an Application, for memory ([`Kept`]), without its lists.
pub(super) struct KeptRow {
    generation: i64,
    serving: Option<StoredServing>,
    serving_generation: i64,
    disabled: bool,
    disabled_generation: i64,
}

impl FromRow for KeptRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            generation: column(row, "lists_generation")?,
            serving: Option::<StoredServing>::from_row(row)?,
            serving_generation: column(row, "serving_generation")?,
            disabled: column(row, "disabled")?,
            disabled_generation: column(row, "disabled_generation")?,
        })
    }
}

impl KeptRow {
    /// What memory keeps of the Application `name`, with its `lists`.
    pub(super) fn into_kept(self, name: &ApplicationName, mut lists: Lists) -> Kept {
        lists.generation = self.generation;
        Kept {
            lists: Arc::new(lists),
            serving: self.serving.map(|serving| Arc::new(serving.of(name))),
            serving_generation: self.serving_generation,
            disabled: self.disabled,
            disabled_generation: self.disabled_generation,
        }
    }
}

/// [`KeptRow`] with its two lists as the arrays `kinds` and `names`
/// (one Application read back).
pub(super) struct ReadBack {
    kept: KeptRow,
    entries: Vec<Named>,
}

impl FromRow for ReadBack {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kinds: Vec<EntryKind> = column(row, "kinds")?;
        let names: Vec<String> = column(row, "names")?;
        let entries = kinds
            .into_iter()
            .zip(names)
            .map(|(kind, name)| Named::of_stored(kind, name))
            .collect::<Result<_, DbError>>()?;
        Ok(Self {
            kept: KeptRow::from_row(row)?,
            entries,
        })
    }
}

impl ReadBack {
    /// What memory keeps of the Application `name`.
    pub(super) fn into_kept(self, name: &ApplicationName) -> Kept {
        let mut lists = Lists::default();
        for entry in &self.entries {
            lists.add(entry);
        }
        self.kept.into_kept(name, lists)
    }
}

/// One Application at start: its `id`, its `name`, whether its row was
/// locked (`locked`: else it is not known), and what memory keeps of it.
pub(super) struct Loaded {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) locked: bool,
    pub(super) kept: KeptRow,
}

impl FromRow for Loaded {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            locked: column(row, "locked")?,
            kept: KeptRow::from_row(row)?,
        })
    }
}

/// An entry at start: the Application it is of (`application_id`) and
/// its `kind` and `name`.
pub(super) struct LoadedEntry {
    pub(super) application: i64,
    pub(super) named: Named,
}

impl FromRow for LoadedEntry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            application: column(row, "application_id")?,
            named: Named::of_stored(column(row, "kind")?, column(row, "name")?)?,
        })
    }
}

/// A Version number as stored (`integer`, above 0) to what the API shows.
pub(super) fn number_of(stored: i32) -> Result<u64, DbError> {
    u64::try_from(stored).map_err(|_| DbError::unexpected("a Version number below 1"))
}

#[cfg(test)]
mod tests {
    use super::{StoredMigrations, recorded_of};
    use tokio_postgres::types::Json;

    /// A column an older program wrote, with entries of other shapes, reads
    /// as it did: an entry that cannot be read is empty, and a column that is
    /// no list is none.
    #[test]
    fn the_migrations_column_reads_as_it_did() {
        let stored: StoredMigrations = serde_json::from_str(
            r#"[{"name":"0001_a","sha256":"ab"},{"name":7},"x",{"sha256":"cd","extra":1}]"#,
        )
        .expect("read");
        let read = recorded_of(Some(Json(stored)));
        let words: Vec<(&str, &str)> = read
            .iter()
            .map(|r| (r.name.as_str(), r.sha256.as_str()))
            .collect();
        assert_eq!(words, [("0001_a", "ab"), ("", ""), ("", ""), ("", "cd")]);
        let none: StoredMigrations = serde_json::from_str(r#"{"name":"x"}"#).expect("read");
        assert!(recorded_of(Some(Json(none))).is_empty());
    }
}
