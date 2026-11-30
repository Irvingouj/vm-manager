//! A table by the schema it is in and its own name.

use serde::{Deserialize, Serialize};

/// A table of an own database or of the platform's: its `schema` and its
/// `name`. On the wire (the local run's control port) it is the list
/// `[schema, name]`, as it was when it was a pair.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "[String; 2]", into = "[String; 2]")]
pub struct TableName {
    pub schema: String,
    pub name: String,
}

impl From<[String; 2]> for TableName {
    fn from([schema, name]: [String; 2]) -> Self {
        Self { schema, name }
    }
}

impl From<TableName> for [String; 2] {
    fn from(table: TableName) -> Self {
        [table.schema, table.name]
    }
}

#[cfg(test)]
mod tests {
    use super::TableName;

    #[test]
    fn a_table_is_the_list_of_its_schema_and_name_on_the_wire() {
        let table = TableName {
            schema: "public".to_owned(),
            name: "notes".to_owned(),
        };
        let text = serde_json::to_string(&table).expect("written");
        assert_eq!(text, r#"["public","notes"]"#);
        let back: TableName = serde_json::from_str(&text).expect("read");
        assert_eq!(back, table);
        assert!(serde_json::from_str::<TableName>(r#"["a","b","c"]"#).is_err());
        assert!(serde_json::from_str::<TableName>(r#"{"schema":"a","name":"b"}"#).is_err());
    }
}
