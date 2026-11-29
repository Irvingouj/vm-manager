use std::sync::Arc;

use serde_json::Value;
use tokio_postgres::{GenericClient, Row};

use crate::own_db::Recorded;
use crate::platform_db::{DbError, column, rfc3339};

use super::types::{
    ApplicationRecord, Disabled, Entry, List, Named, Serving, VersionRecord, declared_of,
};

/// How an Application is looked up.
#[derive(Clone, Copy)]
pub(super) enum Key<'a> {
    Name(&'a str),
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
                ", (SELECT max(v.number) FROM versions v WHERE v.application_id = a.id),
                   a.lists_generation, ",
                rfc3339!("a.disabled_at"),
                ", a.disabled_by
                  FROM applications a WHERE ",
                $condition
            )
        };
    }
    let row = match key {
        Key::Name(name) => {
            client
                .query_opt(application_where!("a.name = $1"), &[&name])
                .await
        }
        Key::Id(id) => {
            client
                .query_opt(application_where!("a.id = $1"), &[&id])
                .await
        }
    }
    .map_err(DbError::from)?;
    let Some(row) = row else { return Ok(None) };
    let id: i64 = column(&row, 0)?;
    let rows = client
        .query(
            concat!(
                "SELECT e.list, e.kind, e.name, u.name, u.email, e.added_by, ",
                rfc3339!("e.added_at"),
                " FROM application_entries e
                  LEFT JOIN users u ON e.kind = 'user' AND u.id = e.name
                  WHERE e.application_id = $1 ORDER BY e.id"
            ),
            &[&id],
        )
        .await
        .map_err(DbError::from)?;
    let mut contributors = Vec::new();
    let mut shared_with = Vec::new();
    for row in &rows {
        let list: &str = column(row, 0)?;
        let entry = entry_of(row, 1)?;
        if list == List::Contributors.stored() {
            contributors.push(entry);
        } else {
            shared_with.push(entry);
        }
    }
    Ok(Some(ApplicationRecord {
        generation: column(&row, 7)?,
        name: column(&row, 1)?,
        description: column(&row, 2)?,
        contributors,
        shared_with,
        serving_version: column::<Option<i32>>(&row, 3)?.map(number_of).transpose()?,
        latest_version: column::<Option<i32>>(&row, 6)?.map(number_of).transpose()?,
        created_by: column(&row, 4)?,
        created_at: column(&row, 5)?,
        disabled: disabled_of(column(&row, 8)?, column(&row, 9)?),
    }))
}

/// A disable in force from its two columns, both set or both null.
pub(super) fn disabled_of(since: Option<String>, by: Option<String>) -> Option<Disabled> {
    Some(Disabled {
        since: since?,
        by: by?,
    })
}

/// An entry from the columns `kind, name, <person's name>, <person's
/// email>, added_by, added_at` from `at` on.
fn entry_of(row: &Row, at: usize) -> Result<Entry, DbError> {
    let kind: &str = column(row, at)?;
    Ok(Entry {
        named: Named::of_stored(kind, column(row, at + 1)?)?,
        name: column(row, at + 2)?,
        email: column(row, at + 3)?,
        added_by: column(row, at + 4)?,
        added_at: column(row, at + 5)?,
    })
}

/// Who the platform knows by an email.
pub(super) enum Person {
    One(String),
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
        .await
        .map_err(DbError::from)?;
    Ok(match rows.as_slice() {
        [] => Person::Nobody,
        [one] => Person::One(column(one, 0)?),
        _ => Person::Several,
    })
}

/// The kinds and the names of `entries`, as two arrays for `unnest`.
fn arrays(entries: &[Named]) -> (Vec<&str>, Vec<&str>) {
    entries.iter().map(Named::stored).unzip()
}

/// Removes `entries` (those there) from the list `list` of the Application
/// `id`, in one statement; answers the entries removed, as they were kept,
/// in the order they had been added.
pub(super) async fn removed_from<C: GenericClient>(
    client: &C,
    id: i64,
    list: &str,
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
                 SELECT g.kind, g.name, u.name, u.email, g.added_by, ",
                rfc3339!("g.added_at"),
                " FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
                  ORDER BY g.id"
            ),
            &[&id, &list, &kinds, &names],
        )
        .await
        .map_err(DbError::from)?;
    rows.iter().map(|row| entry_of(row, 0)).collect()
}

/// Adds `entries` (those not there) to the list `list` of the Application
/// `id`, as added by `by`, in one statement and in their order (an entry
/// given twice is added once; one there keeps its row); answers the
/// entries added, in order.
pub(super) async fn added_to<C: GenericClient>(
    client: &C,
    id: i64,
    list: &str,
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
                 SELECT a.kind, a.name, u.name, u.email, a.added_by, ",
                rfc3339!("a.added_at"),
                " FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  ORDER BY a.id"
            ),
            &[&id, &list, &kinds, &names, &by],
        )
        .await
        .map_err(DbError::from)?;
    rows.iter().map(|row| entry_of(row, 0)).collect()
}

pub(super) fn version_of(row: &Row) -> Result<VersionRecord, DbError> {
    Ok(VersionRecord {
        application: column(row, 0)?,
        number: number_of(column(row, 1)?)?,
        declared_access: column(row, 2)?,
        git_commit: column(row, 3)?,
        bundle_sha256: column(row, 4)?,
        created_by: column(row, 5)?,
        created_at: column(row, 6)?,
        migrations: column(row, 7)?,
        structures: column(row, 8)?,
    })
}

/// A Version's migrations as stored (`[ { name, sha256 } ]`), read back;
/// none for no Version. An entry that cannot be read reads as an empty name
/// and digest, which no migration has: every list diverges from it rather
/// than skip it.
pub(super) fn recorded_of(stored: Option<&Value>) -> Vec<Recorded> {
    let Some(entries) = stored.and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|entry| Recorded {
            name: text_of(entry, "name"),
            sha256: text_of(entry, "sha256"),
        })
        .collect()
}

/// The serving Version of the Application `name` from the columns
/// `number, bundle, declared_access` from `at` on; `None` when `number` is
/// null (no Version serves, or it was not read).
pub(super) fn serving_at(name: &str, row: &Row, at: usize) -> Result<Option<Serving>, DbError> {
    let Some(number) = column::<Option<i32>>(row, at)? else {
        return Ok(None);
    };
    let bundle: &str = column(row, at + 1)?;
    Ok(Some(Serving {
        application: Arc::from(name),
        version: number_of(number)?,
        bundle: Arc::from(bundle),
        declared: Arc::new(declared_of(&column::<Value>(row, at + 2)?)),
    }))
}

/// A Version number as stored (`integer`, above 0) to what the API shows.
pub(super) fn number_of(stored: i32) -> Result<u64, DbError> {
    u64::try_from(stored).map_err(|_| DbError::unexpected("a Version number below 1"))
}

fn text_of(entry: &Value, key: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
