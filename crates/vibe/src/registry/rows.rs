use std::sync::Arc;

use serde::Deserialize;
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::calendar::{Finite, Timestamp};
use crate::open::{Member, ObjectOnly, Open};

use crate::own_db::Recorded;
use crate::platform_db::{DbError, FromRow, Prepared, all, column};
use crate::static_site::{Listed, NotFound, Site};

use super::types::ApplicationName;
use super::types::{
    ApplicationRecord, Declared, Disabled, Entry, EntryKind, Kept, List, Lists, Named, Serving,
    StaticSummary, StoredDeclaration, VersionRecord,
};

/// How an Application is looked up.
#[derive(Clone, Copy)]
pub(super) enum Key<'a> {
    Name(&'a ApplicationName),
    Id(i64),
}

/// The Application by `key`, with both its lists, read on `client` (a
/// transaction's, to see what it changed): two queries.
pub(super) async fn record_of<C: Prepared>(
    client: &C,
    key: Key<'_>,
) -> Result<Option<ApplicationRecord>, DbError> {
    macro_rules! application_where {
        ($condition:literal) => {
            concat!(
                "SELECT a.id, a.name, a.description, a.serving_version, a.created_by, a.created_at, (SELECT max(v.number) FROM versions v WHERE v.application_id = a.id)
                   AS latest_version, a.lists_generation, a.disabled_at, a.disabled_by
                  FROM applications a WHERE a.expires_at IS NULL AND ",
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
    let mut record = ApplicationRecord::from_row(&row)?;
    let rows = client
        .query(
            "SELECT e.list, e.kind, e.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, dg.display_name AS group_name, e.added_by, e.added_at FROM application_entries e
                  LEFT JOIN users u ON e.kind = 'user' AND u.id = e.name
                  LEFT JOIN directory_groups dg ON e.kind = 'group' AND dg.group_id = e.name
                  WHERE e.application_id = $1 ORDER BY e.id",
            &[&record.id],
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
            id: column(row, "id")?,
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
            disabled: disabled_of(
                column::<Finite>(row, "disabled_at")?.0,
                column(row, "disabled_by")?,
            ),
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
pub(super) fn disabled_of(since: Option<Timestamp>, by: Option<String>) -> Option<Disabled> {
    Some(Disabled {
        since: since?,
        by: by?,
    })
}

/// The kinds and the names of `entries`, as two arrays for `unnest`.
fn arrays(entries: &[Named]) -> (Vec<EntryKind>, Vec<&str>) {
    (
        entries.iter().map(Named::stored_kind).collect(),
        entries.iter().map(Named::stored_name).collect(),
    )
}

/// Removes `entries` (those there) from the list `list` of the Application
/// `id`, in one statement; answers the entries removed, as they were kept,
/// in the order they had been added.
pub(super) async fn removed_from<C: Prepared>(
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
            "WITH asked AS (SELECT * FROM unnest($3::text[], $4::text[]) AS t (kind, name)),
                 gone AS (
                    DELETE FROM application_entries e USING asked
                    WHERE e.application_id = $1 AND e.list = $2
                      AND e.kind = asked.kind
                      AND (e.name = asked.name
                           OR (e.kind = 'email' AND lower(e.name) = lower(asked.name)))
                    RETURNING e.id, e.kind, e.name, e.added_by, e.added_at
                 )
                 SELECT g.kind, g.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, dg.display_name AS group_name, g.added_by, g.added_at FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
                  LEFT JOIN directory_groups dg ON g.kind = 'group' AND dg.group_id = g.name
                  ORDER BY g.id",
            &[&id, &list, &kinds, &names],
        )
        .await?;
    all(&rows)
}

/// Adds `entries` (those not there) to the list `list` of the Application
/// `id`, as added by `by`, in one statement and in their order (an entry
/// given twice is added once; one there keeps its row); answers the
/// entries added, in order.
pub(super) async fn added_to<C: Prepared>(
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
            "WITH added AS (
                    INSERT INTO application_entries (application_id, list, kind, name, added_by)
                    SELECT $1, $2, t.kind, t.name, $5
                    FROM unnest($3::text[], $4::text[]) WITH ORDINALITY AS t (kind, name, n)
                    ORDER BY t.n
                    -- An entry there already keeps its row: the same
                    -- entry, or an address there in another letter case.
                    ON CONFLICT DO NOTHING
                    RETURNING id, kind, name, added_by, added_at
                 )
                 SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, dg.display_name AS group_name, a.added_by, a.added_at FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  LEFT JOIN directory_groups dg ON a.kind = 'group' AND dg.group_id = a.name
                  ORDER BY a.id",
            &[&id, &list, &kinds, &names, &by],
        )
        .await?;
    all(&rows)
}

impl FromRow for VersionRecord {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            application_id: column(row, "application_id")?,
            application: column(row, "application")?,
            number: number_of(column(row, "number")?)?,
            declared_access: column::<Json<Open>>(row, "declared_access")?.0,
            git_commit: column(row, "git_commit")?,
            external_repository: column(row, "external_repository")?,
            hosted_receipt: column(row, "hosted_receipt")?,
            bundle_sha256: column(row, "bundle_sha256")?,
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
            migrations: column::<Json<Open>>(row, "migrations")?.0,
            structures: column::<Json<Open>>(row, "structures")?.0,
            static_files: column::<Option<NotFound>>(row, "not_found")?
                .map(|not_found| {
                    Ok::<_, DbError>(StaticSummary {
                        not_found,
                        files: u64::try_from(column::<i64>(row, "static_files")?).unwrap_or(0),
                        bytes: u64::try_from(column::<i64>(row, "static_bytes")?).unwrap_or(0),
                    })
                })
                .transpose()?,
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
#[derive(Debug, Deserialize)]
#[serde(from = "MigrationsRead")]
pub(super) struct StoredMigrations(Vec<Recorded>);

/// What the column is read as before it is a [`StoredMigrations`].
type MigrationsRead = Member<Vec<Member<ObjectOnly<StoredMigration>>>>;

impl From<MigrationsRead> for StoredMigrations {
    /// An entry that cannot be read does not fail the others.
    fn from(read: Member<Vec<Member<ObjectOnly<StoredMigration>>>>) -> Self {
        Self(
            read.into_is()
                .unwrap_or_default()
                .into_iter()
                .map(|entry| {
                    let read = entry.into_is().map(|only| only.0).unwrap_or_default();
                    Recorded {
                        name: read.name.into_is().unwrap_or_default(),
                        sha256: read.sha256.into_is().unwrap_or_default(),
                    }
                })
                .collect(),
        )
    }
}

/// One entry of the `migrations` column: a member that is not text is empty.
#[derive(Default, Deserialize)]
pub(super) struct StoredMigration {
    #[serde(default)]
    name: Member<String>,
    #[serde(default)]
    sha256: Member<String>,
}

/// The serving Version of an Application as the columns `serving_number`,
/// `serving_bundle` and `serving_declared_access` hold it; `None` when
/// `serving_number` is null (no Version serves, or it was not read).
pub(super) struct StoredServing {
    version: u64,
    bundle: Arc<str>,
    declared: Arc<Declared>,
    /// What a path no static file answers does; none for a Version with no
    /// static files.
    not_found: Option<NotFound>,
}

impl StoredServing {
    /// It as the serving Version of the Application `name`, with the files
    /// it lists.
    pub(super) fn of(self, name: &ApplicationName, files: Vec<Listed>) -> Serving {
        Serving {
            application: name.clone(),
            version: self.version,
            bundle: self.bundle,
            declared: self.declared,
            site: self
                .not_found
                .map(|not_found| Arc::new(Site::new(not_found, files))),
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
            declared: column::<Json<StoredDeclaration>>(row, "serving_declared_access")?
                .0
                .levels()
                .bound(
                    column(row, "serving_id")?,
                    super::types::PrivateFiles::from_row(row)?,
                ),
            not_found: column(row, "serving_not_found")?,
        }))
    }
}

/// What `lists_generation`, `serving_*`, `disabled` and `disabled_generation`
/// say of an Application, for memory ([`Kept`]), without its lists.
pub(super) struct KeptRow {
    id: i64,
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
            id: column(row, "serving_id")?,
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
    pub(super) fn into_kept(
        self,
        name: &ApplicationName,
        mut lists: Lists,
        files: Vec<Listed>,
    ) -> Kept {
        lists.generation = self.generation;
        Kept {
            id: self.id,
            lists: Arc::new(lists),
            serving: self
                .serving
                .map(|serving| Arc::new(serving.of(name, files))),
            serving_generation: self.serving_generation,
            disabled: self.disabled,
            disabled_generation: self.disabled_generation,
        }
    }
}

/// One entry of the aggregated column `entries` of an Application read back.
#[derive(Deserialize)]
struct EntryRow {
    kind: EntryKind,
    name: String,
}

/// [`KeptRow`] with its two lists as the one aggregated column `entries`
/// (one Application read back).
pub(super) struct ReadBack {
    kept: KeptRow,
    entries: Vec<Named>,
}

impl FromRow for ReadBack {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let Json(listed): Json<Vec<EntryRow>> = column(row, "entries")?;
        let entries = listed
            .into_iter()
            .map(|one| Named::of_stored(one.kind, one.name))
            .collect();
        Ok(Self {
            kept: KeptRow::from_row(row)?,
            entries,
        })
    }
}

impl ReadBack {
    /// What memory keeps of the Application `name`.
    pub(super) fn into_kept(self, name: &ApplicationName, files: Vec<Listed>) -> Kept {
        let mut lists = Lists::default();
        for entry in &self.entries {
            lists.add(entry);
        }
        self.kept.into_kept(name, lists, files)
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
            named: Named::of_stored(column(row, "kind")?, column(row, "name")?),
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
