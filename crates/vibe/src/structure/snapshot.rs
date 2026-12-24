//! Only the names needed for a report leave the pull worker in clear text.
//! Compare the other parts of the fingerprint by digest, including enum
//! definitions once per enum, even if many columns use the same type.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Failed, Hashing, Kind, Scalar, Structure, TableName};

#[derive(Serialize, Deserialize)]
struct Snapshot {
    relations: Vec<Relation>,
}

#[derive(Serialize, Deserialize)]
struct Relation {
    table: TableName,
    kind: Kind,
    constraints: String,
    columns: BTreeMap<String, Field>,
}

#[derive(Serialize, Deserialize)]
struct Field {
    position: usize,
    printed: String,
    attributes: String,
}

fn digest(value: &impl Serialize) -> Result<String, Failed> {
    let mut hashing = Hashing(Sha256::new());
    serde_json::to_writer(&mut hashing, value).map_err(|_| Failed::Unavailable)?;
    Ok(crate::hex::encode(&hashing.0.finalize()))
}

pub(super) fn encode(structure: &Structure) -> Result<Vec<u8>, Failed> {
    let enums = structure
        .enums
        .iter()
        .map(|e| digest(&(&e.schema, &e.name, &e.labels)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut relations = Vec::with_capacity(structure.relations.len());
    for relation in &structure.relations {
        let mut columns = BTreeMap::new();
        for (position, c) in relation.columns.iter().enumerate() {
            let labels = match c.ty.scalar {
                Scalar::Enum(index) => enums.get(index),
                Scalar::Oid(_) => None,
            };
            // The saved names outlive the catalog rows.
            columns.insert(
                c.name.clone(),
                Field {
                    position,
                    printed: digest(&c.printed)?,
                    attributes: digest(&(
                        c.not_null,
                        c.identity,
                        c.generated,
                        &c.expression,
                        labels,
                    ))?,
                },
            );
        }
        relations.push(Relation {
            table: TableName {
                schema: relation.schema.clone(),
                name: relation.name.clone(),
            },
            kind: relation.kind,
            constraints: digest(&(
                &relation.primary_key,
                &relation.uniques,
                &relation.foreign_keys,
            ))?,
            columns,
        });
    }
    // The catalog byte limit bounds the construction above. Also cap the
    // stored encoding (including digest expansion) at 16 MiB.
    let bytes = serde_json::to_vec(&Snapshot { relations }).map_err(|_| Failed::Unavailable)?;
    if bytes.len() > 4 * super::MAX_BYTES {
        return Err(Failed::TooLarge);
    }
    Ok(bytes)
}

words! {
    Difference {
        Added => "added",
        Removed => "removed",
        Retyped => "retyped",
        Changed => "changed",
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ObjectChange {
    pub schema: String,
    pub table: String,
    pub column: Option<String>,
    pub change: Difference,
    pub breaking: bool,
}

#[derive(Default)]
pub(crate) struct Summary {
    pub changes: Vec<ObjectChange>,
    pub more: usize,
    pub breaking: bool,
}

impl Summary {
    fn record(&mut self, table: &TableName, column: Option<&str>, change: Difference) {
        let breaking = matches!(change, Difference::Removed | Difference::Retyped);
        self.breaking |= breaking;
        if self.changes.len() == 50 {
            self.more += 1;
            return;
        }
        // Only the first fifty names survive the comparison.
        self.changes.push(ObjectChange {
            schema: table.schema.clone(),
            table: table.name.clone(),
            column: column.map(str::to_owned),
            change,
            breaking,
        });
    }

    fn relation(&mut self, old: &Relation, new: &Relation) {
        let table = &new.table;
        if old.kind != new.kind {
            self.record(table, None, Difference::Retyped);
        } else if old.constraints != new.constraints || reordered(old, new) {
            self.record(table, None, Difference::Changed);
        }
        for (column, before) in &old.columns {
            let change = match new.columns.get(column) {
                None => Difference::Removed,
                Some(after) if before.printed != after.printed => Difference::Retyped,
                Some(after) if before.attributes != after.attributes => Difference::Changed,
                Some(_) => continue,
            };
            self.record(table, Some(column), change);
        }
        for column in new.columns.keys() {
            if !old.columns.contains_key(column) {
                self.record(table, Some(column), Difference::Added);
            }
        }
    }
}

// Insertions and removals shift positions without reordering survivors.
fn reordered(old: &Relation, new: &Relation) -> bool {
    let mut common: Vec<_> = old
        .columns
        .iter()
        .filter_map(|(column, before)| {
            new.columns
                .get(column)
                .map(|after| (before.position, after.position))
        })
        .collect();
    common.sort_unstable();
    !common.iter().map(|(_, position)| position).is_sorted()
}

impl Snapshot {
    fn by_name(&self) -> BTreeMap<&TableName, &Relation> {
        self.relations.iter().map(|r| (&r.table, r)).collect()
    }
}

pub(crate) fn compare(built: &[u8], current: &[u8]) -> Result<Summary, serde_json::Error> {
    let before: Snapshot = crate::open::read(built)?;
    let after: Snapshot = crate::open::read(current)?;
    let old = before.by_name();
    let new = after.by_name();
    let mut summary = Summary::default();
    for (table, relation) in &old {
        match new.get(table) {
            Some(after) => summary.relation(relation, after),
            None => summary.record(table, None, Difference::Removed),
        }
    }
    for table in new.keys() {
        if !old.contains_key(table) {
            summary.record(table, None, Difference::Added);
        }
    }
    Ok(summary)
}
