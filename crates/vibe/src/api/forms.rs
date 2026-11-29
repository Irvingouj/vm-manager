use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::own_db::Migration;
use crate::platform_db::IDENTIFIER_BYTES;
use crate::registry::{Access, Asked, Change, DeclaredAccess, List, Named, NewVersion, Resource};
use crate::resources::{self, Connection, Login, NewReach, NewResource, ResourceKind, level_of};
use crate::structure;

/// `POST /v1/applications`
pub(super) struct CreateApplication {
    pub(super) name: String,
    pub(super) description: Option<String>,
}

pub(super) const CREATE_FORM: &str = r#"{ "name": "<name>", "description": "<text, optional>" }"#;

impl CreateApplication {
    pub(super) fn read(body: &[u8]) -> Result<Self, String> {
        let object = Object::read(body)?;
        Ok(Self {
            name: object.required("name")?,
            description: object.optional("description")?,
        })
    }
}

/// `POST /v1/applications/<name>/versions`
pub(super) const VERSION_FORM: &str = r#"{ "bundle": "<the classic script>", "declared_access": { "resources": { "<name>": { "kind": "postgres" | "storage", "access": "structure|read|write" } } }, "git_commit": "<40 hex characters>", "migrations": [ { "name": "<1 to 200 letters, digits, _ and ->", "sql": "<the file drizzle-kit generated>" } ] (optional), "structures": { "<a declared Resource>": "sha256:<64 lower-case hex>" } (optional) }"#;

/// The most characters a migration's name has.
const MAX_MIGRATION_NAME: usize = 200;

/// A Version's `migrations`: absent or `null`, none; otherwise an array of
/// `{ name, sql }`, each key once, names of 1 to 200 ASCII letters, digits,
/// `_` and `-`, unique in the list; no text holding NUL, which Postgres
/// cannot take.
fn read_migrations(object: &Object<'_>) -> Result<Vec<Migration>, String> {
    let Some(value) = object.0.get("migrations") else {
        return Ok(Vec::new());
    };
    if value.get() == "null" {
        return Ok(Vec::new());
    }
    let entries: Vec<&RawValue> =
        serde_json::from_str(value.get()).map_err(|_| "migrations is not an array".to_owned())?;
    let mut migrations: Vec<Migration> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let entry = Object::read_value(entry).map_err(|e| format!("migrations[{index}]: {e}"))?;
        let name: String = entry
            .required("name")
            .map_err(|e| format!("migrations[{index}]: {e}"))?;
        let sql: String = entry
            .required("sql")
            .map_err(|e| format!("migrations[{index}]: {e}"))?;
        let well_named = !name.is_empty()
            && name.len() <= MAX_MIGRATION_NAME
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !well_named {
            return Err(format!(
                "migrations[{index}].name is not 1 to 200 letters, digits, _ and -"
            ));
        }
        if sql.contains('\0') {
            return Err(format!("migrations[{index}].sql holds a NUL character"));
        }
        if migrations.iter().any(|m| m.name == name) {
            return Err(format!("migrations[{index}].name is given twice"));
        }
        migrations.push(Migration::new(name, sql));
    }
    Ok(migrations)
}

/// A Version's `structures`: absent or `null`, none; otherwise an object,
/// each key once, each key a Resource the Version declares and each value a
/// fingerprint.
fn read_structures(
    object: &Object<'_>,
    declared: &BTreeMap<String, Resource>,
) -> Result<BTreeMap<String, String>, String> {
    let Some(value) = object.0.get("structures") else {
        return Ok(BTreeMap::new());
    };
    if value.get() == "null" {
        return Ok(BTreeMap::new());
    }
    let entries =
        Object::read_value(value).map_err(|e| format!("structures is not an object: {e}"))?;
    let mut structures = BTreeMap::new();
    for (name, value) in entries.0 {
        match declared.get(&name) {
            None => {
                return Err("structures names a Resource the Version does not declare".into());
            }
            Some(resource) if resource.kind == ResourceKind::Storage => {
                return Err(
                    "structures names a Resource declared storage, which has no structure".into(),
                );
            }
            Some(_) => {}
        }
        let fingerprint: String = serde_json::from_str(value.get())
            .map_err(|_| "a value of structures is not a string".to_owned())?;
        if !structure::is_fingerprint(&fingerprint) {
            return Err("a value of structures is not sha256: and 64 lower-case hex digits".into());
        }
        structures.insert(name, fingerprint);
    }
    Ok(structures)
}

pub(crate) fn read_version(body: &[u8]) -> Result<NewVersion, String> {
    let object = Object::read(body)?;
    let git_commit: String = object.required("git_commit")?;
    if git_commit.len() != 40 || !git_commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("git_commit is not 40 hex characters".into());
    }
    let declared = object.object("declared_access")?;
    let mut resources = BTreeMap::new();
    for (name, value) in declared.object("resources")?.0 {
        let resource =
            Object::read_value(value).map_err(|e| format!("the Resource {name:?}: {e}"))?;
        let resource = Resource {
            kind: resource.required("kind")?,
            access: resource.required("access")?,
        };
        if resource.kind == ResourceKind::Storage && matches!(resource.access, Access::Structure) {
            return Err(format!(
                "the Resource {name:?} is declared storage, whose access is read or write, not structure"
            ));
        }
        resources.insert(name, resource);
    }
    let structures = read_structures(&object, &resources)?;
    Ok(NewVersion {
        bundle: object.required("bundle")?,
        declared_access: DeclaredAccess { resources },
        git_commit,
        migrations: read_migrations(&object)?,
        structures,
    })
}

/// `POST /v1/resources`
pub(super) const RESOURCE_FORM: &str = r#"{ "name": "<name>", "kind": "postgres" | "storage", "description": "<text>", "owner": "<text>", "contact": "<whom to ask for access>", "connection": { "host": "<host>", "port": <1 to 65535>, "database": "<database>", "read": { "role": "<role>", "password": "<password>" }, "write": { "role": "<role>", "password": "<password>" } (optional), "structure": { "role": "<role>", "password": "<password>" } (optional) } (for kind "postgres"; a Storage Resource has "location": { "backend": "directory", "directory": "<an absolute path beneath the storage root>" } instead of "connection") }"#;

/// A Resource to register, as the body asks.
pub(super) enum ToRegister {
    Database(NewResource),
    /// A Storage Resource on `directory`, not yet checked.
    Storage {
        name: String,
        description: String,
        owner: String,
        contact: String,
        directory: String,
    },
}

/// `PUT /v1/resources/<name>/location`
pub(super) const LOCATION_FORM: &str =
    r#"{ "backend": "directory", "directory": "<an absolute path beneath the storage root>" }"#;

/// The directory of a change of location. Its problems are fixed words that
/// never name what was sent.
pub(super) fn read_location(body: &[u8]) -> Result<String, &'static str> {
    const LOCATION: &str = "the body is not an object { backend: \"directory\", directory: <a string> } with each key once";
    let object = Object::read(body).map_err(|_| LOCATION)?;
    let backend: String = object.fixed("backend", LOCATION)?;
    if backend != "directory" {
        return Err("backend is not \"directory\", the one backend there is");
    }
    object.fixed("directory", LOCATION)
}

/// Reads a Resource to register. Its problems are told in fixed words that
/// name a field, never anything the body holds.
pub(super) fn read_resource(body: &[u8]) -> Result<ToRegister, &'static str> {
    const PORT: &str = "connection.port is missing or not a number from 1 to 65535";
    let object =
        Object::read(body).map_err(|_| "the body is not a JSON object with each key once")?;
    let kind: String = object.fixed("kind", "kind is missing or not a string")?;
    let name = object.fixed("name", "name is missing or not a string")?;
    let description: String =
        object.fixed("description", "description is missing or not a string")?;
    let owner: String = object.fixed("owner", "owner is missing or not a string")?;
    let contact: String = object.fixed("contact", "contact is missing or not a string")?;
    /// Bounds of a text of a Resource, as "Registering a database,
    /// checked: What the fields take" gives them.
    fn text_bounds(
        value: &str,
        min: usize,
        max: usize,
        line_ends: bool,
        field: &'static str,
    ) -> Result<(), &'static str> {
        const SIZE: &str = " is not within its bounds";
        const CONTROL: &str = " has a control character it may not have";
        if value.len() < min || value.len() > max || value.contains('\0') {
            return Err(match field {
                "description" => "description is 2,048 bytes at most, with no NUL",
                "owner" => "owner is 1 to 256 bytes, with no NUL",
                "contact" => "contact is 1 to 256 bytes, with no NUL",
                _ => SIZE,
            });
        }
        if value
            .chars()
            .any(|c| c.is_control() && !(line_ends && (c == '\n' || c == '\r')))
        {
            return Err(match field {
                "description" => "description has a control character other than a line end",
                "owner" => "owner has a control character",
                "contact" => "contact has a control character",
                _ => CONTROL,
            });
        }
        Ok(())
    }
    text_bounds(&description, 0, 2_048, true, "description")?;
    text_bounds(&owner, 1, 256, false, "owner")?;
    text_bounds(&contact, 1, 256, false, "contact")?;
    match ResourceKind::of(&kind) {
        Some(ResourceKind::Postgres) => {
            if object.0.contains_key("location") {
                return Err("a postgres Resource has connection and no location");
            }
        }
        Some(ResourceKind::Storage) => {
            if object.0.contains_key("connection") {
                return Err("a storage Resource has location and no connection");
            }
            const LOCATION: &str = "location is missing or not an object { backend: \"directory\", directory: <a string> } with each key once";
            let location = object.object("location").map_err(|_| LOCATION)?;
            let backend: String = location.fixed("backend", LOCATION)?;
            if backend != "directory" {
                return Err("location.backend is not \"directory\", the one backend there is");
            }
            let directory = location.fixed("directory", LOCATION)?;
            return Ok(ToRegister::Storage {
                name,
                description,
                owner,
                contact,
                directory,
            });
        }
        None => return Err("kind is not \"postgres\" or \"storage\""),
    }
    let connection = object
        .object("connection")
        .map_err(|_| "connection is missing or not an object with each key once")?;
    let host: String = connection.fixed("host", "connection.host is missing or not a string")?;
    let port: u16 = connection.fixed("port", PORT)?;
    let database: String =
        connection.fixed("database", "connection.database is missing or not a string")?;
    const HOST: &str = "connection.host is 1 to 253 bytes, with no NUL";
    const DATABASE: &str = "connection.database is 1 to 63 bytes, with no NUL";
    const ROLE: &str = "a login's role is 1 to 63 bytes, with no NUL";
    const PASSWORD: &str = "a login's password is 1 to 1,024 bytes, with no NUL";
    let bounded = |value: &str, min: usize, max: usize, message: &'static str| {
        if value.len() < min || value.len() > max || value.contains('\0') {
            Err(message)
        } else {
            Ok(())
        }
    };
    let read = connection
        .object("read")
        .map_err(|_| "connection.read is missing or not an object with each key once")?;
    let role: String = read.fixed("role", "connection.read.role is missing or not a string")?;
    let password: String = read.fixed(
        "password",
        "connection.read.password is missing or not a string",
    )?;
    // Optional; `null` is the same as none.
    let write = match connection.0.get("write") {
        None => None,
        Some(value) if value.get() == "null" => None,
        Some(value) => {
            const WRITE: &str = "connection.write is not an object with each key once, holding role and password as strings";
            let write = Object::read_value(value).map_err(|_| WRITE)?;
            Some(Login::new(
                write.fixed("role", WRITE)?,
                write.fixed("password", WRITE)?,
            ))
        }
    };
    // Optional too; `null` is the same as none.
    let structure = match connection.0.get("structure") {
        None => None,
        Some(value) if value.get() == "null" => None,
        Some(value) => {
            const STRUCTURE: &str = "connection.structure is not an object with each key once, holding role and password as strings";
            let structure = Object::read_value(value).map_err(|_| STRUCTURE)?;
            Some(Login::new(
                structure.fixed("role", STRUCTURE)?,
                structure.fixed("password", STRUCTURE)?,
            ))
        }
    };
    bounded(&host, 1, 253, HOST)?;
    bounded(&database, 1, IDENTIFIER_BYTES, DATABASE)?;
    bounded(&role, 1, IDENTIFIER_BYTES, ROLE)?;
    bounded(&password, 1, 1_024, PASSWORD)?;
    for login in [write.as_ref(), structure.as_ref()].into_iter().flatten() {
        bounded(login.role(), 1, IDENTIFIER_BYTES, ROLE)?;
        bounded(login.password(), 1, 1_024, PASSWORD)?;
    }
    if port == 0 {
        return Err(PORT);
    }
    Ok(ToRegister::Database(NewResource {
        name,
        description,
        owner,
        contact,
        reach: NewReach::Database(Connection::new(
            host,
            port,
            database,
            Login::new(role, password),
            write,
            structure,
        )),
    }))
}

/// `POST /v1/resources/<name>/grants`
pub(super) const GRANT_FORM: &str = r#"{ "group": "<Group: 1 to 256 bytes, no control characters>", "access": "structure|read|write" }"#;

pub(super) fn read_grant(body: &[u8]) -> Result<(String, authz::AccessLevel), String> {
    let object = Object::read(body)?;
    let group: String = object.required("group")?;
    let access: String = object.required("access")?;
    if !resources::is_group(&group) {
        return Err("group is not 1 to 256 bytes without control characters".into());
    }
    let level = level_of(&access)
        .ok_or_else(|| "access is not one of structure, read, write".to_owned())?;
    Ok((group, level))
}

/// `POST /v1/applications/<name>/go-back`
pub(super) const GO_BACK_FORM: &str =
    r#"{ "from": <the serving Version's number>, "to": <a Version below it, optional> }"#;

/// The body of a go-back: `from`, a positive integer, and `to`, a positive
/// integer below it or `from - 1` when absent or `null` (0 when `from` is
/// 1: there is none).
pub(super) fn read_go_back(body: &[u8]) -> Result<(u64, u64), String> {
    let object = Object::read(body)?;
    let from: u64 = object.required("from")?;
    if from == 0 {
        return Err("from is not a positive integer".into());
    }
    match object.optional::<u64>("to")? {
        None => Ok((from, from - 1)),
        Some(to) if to == 0 || to >= from => Err(
            "to is not a positive integer below from: only an earlier Version can be gone back to"
                .into(),
        ),
        Some(to) => Ok((from, to)),
    }
}

/// `POST /v1/applications/<name>/contributors`
pub(super) const CONTRIBUTORS_FORM: &str = r#"{ "add": [ { "user": "<user id>" } | { "group": "<Group>" } | { "email": "<address>" }, ... ], "remove": [ ... ] } (each optional, together 1 to 100 entries, no entry in both)"#;

/// `POST /v1/applications/<name>/sharing`
pub(super) const SHARING_FORM: &str = r#"{ "add": [ { "user": "<user id>" } | { "group": "<Group>" } | { "everyone": true } | { "email": "<address>" }, ... ], "remove": [ ... ] } (each optional, together 1 to 100 entries, no entry in both)"#;

/// The most entries one change of a list holds, `add` and `remove`
/// together.
const MAX_ENTRIES_A_CHANGE: usize = 100;

/// The longest a user id, a Group or an email may be, in bytes.
pub(crate) const MAX_ENTRY_BYTES: usize = 256;

/// One entry of a change: exactly one of `user`, `group`, `everyone` (for
/// whom it is shared with only, and only `true`) and `email`; other keys
/// are ignored.
fn read_entry(value: &RawValue, list: List) -> Result<Asked, String> {
    let entry = Object::read_value(value)?;
    let text = |key: &str| -> Result<Option<String>, String> {
        match entry.0.get(key) {
            None => Ok(None),
            Some(value) => {
                let text: String = serde_json::from_str(value.get())
                    .map_err(|_| format!("{key} is not a string"))?;
                if resources::fits_text(&text, MAX_ENTRY_BYTES) {
                    Ok(Some(text))
                } else {
                    Err(format!(
                        "{key} is not 1 to {MAX_ENTRY_BYTES} bytes without control characters"
                    ))
                }
            }
        }
    };
    let user = text("user")?;
    let group = text("group")?;
    let email = text("email")?;
    let everyone = match entry.0.get("everyone") {
        None => false,
        Some(value) if value.get() == "true" => true,
        Some(_) => return Err("everyone is not true".into()),
    };
    if everyone && list == List::Contributors {
        return Err("everyone cannot be a Contributor: name a person or a Group".into());
    }
    match (user, group, email, everyone) {
        (Some(id), None, None, false) => Ok(Asked::Entry(Named::User(id))),
        (None, Some(group), None, false) => Ok(Asked::Entry(Named::Group(group))),
        (None, None, Some(email), false) => Ok(Asked::Email(email)),
        (None, None, None, true) => Ok(Asked::Entry(Named::Everyone)),
        (None, None, None, false) => {
            Err("an entry names nothing: give user, group, email or everyone".into())
        }
        _ => Err(
            "an entry names more than one thing: give one of user, group, email, everyone".into(),
        ),
    }
}

/// The body of a change of `list`: `add` and `remove`, each an array when
/// given, at least one given, 1 to [`MAX_ENTRIES_A_CHANGE`] entries in all,
/// none in both (an email compared letter case ignored).
pub(super) fn read_change(body: &[u8], list: List) -> Result<Change, String> {
    let object = Object::read(body)?;
    let mut lists: [Vec<Asked>; 2] = [Vec::new(), Vec::new()];
    let mut given = false;
    for (key, into) in ["add", "remove"].into_iter().zip(&mut lists) {
        let Some(value) = object.0.get(key) else {
            continue;
        };
        given = true;
        let entries: Vec<&RawValue> = serde_json::from_str(value.get())
            .map_err(|_| format!("{key} is not an array of entries"))?;
        if entries.len() > MAX_ENTRIES_A_CHANGE {
            return Err(format!(
                "more than {MAX_ENTRIES_A_CHANGE} entries in one request"
            ));
        }
        for (index, entry) in entries.into_iter().enumerate() {
            into.push(read_entry(entry, list).map_err(|e| format!("{key}[{index}]: {e}"))?);
        }
    }
    let [add, remove] = lists;
    if !given {
        return Err("neither add nor remove is given".into());
    }
    let count = add.len().saturating_add(remove.len());
    if count == 0 {
        return Err("no entry is given".into());
    }
    if count > MAX_ENTRIES_A_CHANGE {
        return Err(format!(
            "more than {MAX_ENTRIES_A_CHANGE} entries in one request"
        ));
    }
    let same = |a: &Asked, b: &Asked| match (a, b) {
        (Asked::Email(a), Asked::Email(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => a == b,
    };
    if add.iter().any(|a| remove.iter().any(|r| same(a, r))) {
        return Err("the same entry is both in add and in remove".into());
    }
    Ok(Change { list, add, remove })
}

/// A JSON object read strictly: an object (never an array standing in for
/// one), each key at most once, and its values kept as text until asked
/// for by type. Keys the request does not have are ignored.
pub(super) struct Object<'a>(BTreeMap<String, &'a RawValue>);

impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = Object<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Object<'de>, M::Error> {
                let mut entries = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
                    if entries.contains_key(&key) {
                        return Err(de::Error::custom(format_args!(
                            "the key {key:?} is given twice"
                        )));
                    }
                    entries.insert(key, value);
                }
                Ok(Object(entries))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

impl<'a> Object<'a> {
    pub(super) fn read(json: &'a [u8]) -> Result<Self, String> {
        serde_json::from_slice(json).map_err(|e| e.to_string())
    }

    fn read_value(value: &'a RawValue) -> Result<Self, String> {
        serde_json::from_str(value.get()).map_err(|e| e.to_string())
    }

    fn required<T: DeserializeOwned>(&self, key: &str) -> Result<T, String> {
        let value = self.0.get(key).ok_or_else(|| format!("{key} is missing"))?;
        serde_json::from_str(value.get()).map_err(|e| format!("{key}: {e}"))
    }

    /// Absent and `null` are both `None`.
    fn optional<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, String> {
        match self.0.get(key) {
            None => Ok(None),
            Some(value) => serde_json::from_str(value.get()).map_err(|e| format!("{key}: {e}")),
        }
    }

    /// Like [`Object::required`], with `problem` as the only message.
    fn fixed<T: DeserializeOwned>(
        &self,
        key: &str,
        problem: &'static str,
    ) -> Result<T, &'static str> {
        self.required(key).map_err(|_| problem)
    }

    fn object(&self, key: &str) -> Result<Object<'a>, String> {
        let value = self.0.get(key).ok_or_else(|| format!("{key} is missing"))?;
        Self::read_value(value).map_err(|e| format!("{key}: {e}"))
    }
}

pub(super) const PATCH_FORM: &str =
    r#"{ "description"?: "<text>", "owner"?: "<text>", "contact"?: "<text>" } (at least one)"#;

/// `PATCH /v1/resources/<name>`: the fields given, each checked as a
/// registration's.
pub(super) struct TextChange {
    pub(super) description: Option<String>,
    pub(super) owner: Option<String>,
    pub(super) contact: Option<String>,
}

impl TextChange {
    pub(super) fn fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.description.is_some() {
            fields.push("description");
        }
        if self.owner.is_some() {
            fields.push("owner");
        }
        if self.contact.is_some() {
            fields.push("contact");
        }
        fields
    }
}

pub(super) const LOGINS_FORM: &str = r#"{ "host"?: "<host>", "port"?: <1 to 65535>, "database"?: "<database>", "read"?: { "role", "password" }, "write"?: { "role", "password" } | null, "structure"?: { "role", "password" } | null } (at least one)"#;

/// `PUT .../connection`: the members given, each checked as a
/// registration's.
#[derive(Default)]
pub(super) struct LoginsChange {
    pub(super) host: Option<String>,
    pub(super) port: Option<u16>,
    pub(super) database: Option<String>,
    pub(super) read: Option<resources::Login>,
    pub(super) write: Option<Option<resources::Login>>,
    pub(super) structure: Option<Option<resources::Login>>,
    pub(super) members: Vec<&'static str>,
}

pub(super) fn read_logins_change(body: &[u8]) -> Result<LoginsChange, &'static str> {
    const HOST: &str = "host is 1 to 253 bytes, with no NUL";
    const DATABASE: &str = "database is 1 to 63 bytes, with no NUL";
    const ROLE: &str = "a login's role is 1 to 63 bytes, with no NUL";
    const PASSWORD: &str = "a login's password is 1 to 1,024 bytes, with no NUL";
    let object =
        Object::read(body).map_err(|_| "the body is not a JSON object with each key once")?;
    let bounded = |value: &str, min: usize, max: usize, message: &'static str| {
        if value.len() < min || value.len() > max || value.contains('\0') {
            Err(message)
        } else {
            Ok(())
        }
    };
    let login = |value: &RawValue| -> Result<resources::Login, &'static str> {
        let login = Object::read_value(value)
            .map_err(|_| "a login is not an object { role, password } with each key once")?;
        let role: String = login.fixed("role", "a login's role is missing or not a string")?;
        let password: String =
            login.fixed("password", "a login's password is missing or not a string")?;
        bounded(&role, 1, IDENTIFIER_BYTES, ROLE)?;
        bounded(&password, 1, 1_024, PASSWORD)?;
        Ok(resources::Login::new(role, password))
    };
    let mut change = LoginsChange::default();
    if let Some(value) = object.0.get("host") {
        let host: String = serde_json::from_str(value.get()).map_err(|_| "host is not a string")?;
        bounded(&host, 1, 253, HOST)?;
        change.host = Some(host);
        change.members.push("host");
    }
    if let Some(value) = object.0.get("port") {
        let port: u16 = serde_json::from_str(value.get())
            .map_err(|_| "port is not a number from 1 to 65535")?;
        if port == 0 {
            return Err("port is not a number from 1 to 65535");
        }
        change.port = Some(port);
        change.members.push("port");
    }
    if let Some(value) = object.0.get("database") {
        let database: String =
            serde_json::from_str(value.get()).map_err(|_| "database is not a string")?;
        bounded(&database, 1, IDENTIFIER_BYTES, DATABASE)?;
        change.database = Some(database);
        change.members.push("database");
    }
    if let Some(value) = object.0.get("read") {
        if value.get() == "null" {
            return Err("read cannot be removed: a Resource always has its read login");
        }
        change.read = Some(login(value)?);
        change.members.push("read");
    }
    for (member, slot) in [
        ("write", &mut change.write),
        ("structure", &mut change.structure),
    ] {
        let Some(value) = object.0.get(member) else {
            continue;
        };
        *slot = if value.get() == "null" {
            Some(None)
        } else {
            Some(Some(login(value)?))
        };
        change.members.push(member);
    }
    if change.members.is_empty() {
        return Err("at least one member of the connection must be given");
    }
    Ok(change)
}

pub(super) fn read_text_change(body: &[u8]) -> Result<TextChange, &'static str> {
    let object =
        Object::read(body).map_err(|_| "the body is not a JSON object with each key once")?;
    let mut change = TextChange {
        description: None,
        owner: None,
        contact: None,
    };
    for (field, slot) in [
        ("description", &mut change.description),
        ("owner", &mut change.owner),
        ("contact", &mut change.contact),
    ] {
        let Some(value) = object.0.get(field) else {
            continue;
        };
        let text: String = serde_json::from_str(value.get()).map_err(|_| match field {
            "description" => "description is not a string",
            "owner" => "owner is not a string",
            _ => "contact is not a string",
        })?;
        let (min, max, line_ends) = match field {
            "description" => (0, 2_048, true),
            _ => (1, 256, false),
        };
        if text.len() < min || text.len() > max || text.contains('\0') {
            return Err(match field {
                "description" => "description is 2,048 bytes at most, with no NUL",
                "owner" => "owner is 1 to 256 bytes, with no NUL",
                _ => "contact is 1 to 256 bytes, with no NUL",
            });
        }
        if text
            .chars()
            .any(|c| c.is_control() && !(line_ends && (c == '\n' || c == '\r')))
        {
            return Err(match field {
                "description" => "description has a control character other than a line end",
                "owner" => "owner has a control character",
                _ => "contact has a control character",
            });
        }
        *slot = Some(text);
    }
    if change.description.is_none() && change.owner.is_none() && change.contact.is_none() {
        return Err("at least one of description, owner or contact is needed");
    }
    Ok(change)
}
