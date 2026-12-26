//! The bodies the API reads (ADR 0029, ADR 0030): each a type that derives
//! `Deserialize`, refuses a member it does not have, and is read by
//! [`super::extract::ApiJson`]; what a body holds that its type cannot say
//! (a bound, a name, a choice between two members) is checked by the type's
//! own method after, with a [`FormProblem`] that names the member and never
//! holds a value (a Resource's body holds passwords: none of these types
//! prints, and no problem repeats anything the request wrote but a member's
//! name).
//!
//! A map in a body is a [`UniqueMap`]: a derive keeps the last of two
//! members of one name, and a Declared access that names a Resource twice
//! must be refused, not decided by the last.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use super::error::ApiError;
use super::extract::{ApiJson, Sends};
pub(crate) use crate::bounded::{AtMost, TOO_MANY, UniqueMap};
use crate::open::ObjectOnly;
use crate::own_db::Migration;
use crate::platform_db::IDENTIFIER_BYTES;
use crate::registry::{
    ApplicationName, Asked, Change, DeclaredAccess, List, NameProblem, NewVersion, Resource,
    VersionSource,
};
use crate::resource_changes::{LoginsChange, TextChange};
use crate::resource_name::{JobName, MAX_NAMES, Names, SecretName};
use crate::resources::{Connection, DatabaseHost, Login, ResourceKind};
use crate::structure;
use crate::user::UserId;
use crate::version_number::{GoBack, VersionNumber};
pub(crate) use crate::who::{EntryIn, EntryProblem, Takes, given};
use authz::AccessLevel;

/// Why a body that is the JSON asked for holds what the path cannot take:
/// the sentence the API answers `malformed` with. Never a value of the body.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FormProblem {
    /// A fixed sentence.
    #[error("{0}")]
    Fixed(&'static str),
    /// The same person is in `add` and in `remove`.
    #[error("the person {person:?} is both in add and in remove (once by user id, once by email)")]
    SameInBoth { person: String },
    /// A Resource declared storage with the access `structure`.
    #[error(
        "the Resource {name:?} is declared storage, whose access is read or write, not structure"
    )]
    StorageStructure { name: String },
    /// An entry of `add` or `remove`: what is wrong with it.
    #[error("{list}[{index}]: {inner}")]
    Entry {
        list: &'static str,
        index: usize,
        inner: Box<FormProblem>,
    },
    #[error("more than {MAX_ENTRIES_A_CHANGE} entries in one request")]
    TooManyEntries,
    #[error("{key} is not 1 to {MAX_ENTRY_BYTES} bytes without control characters")]
    EntryBounds { key: &'static str },
    #[error("{}", EntryProblem::NotAnAddress)]
    NotAnAddress,
    #[error("migrations[{index}].name is not 1 to 200 letters, digits, _ and -")]
    MigrationName { index: usize },
    #[error("migrations[{index}].sql holds a NUL character")]
    MigrationNul { index: usize },
    #[error("migrations[{index}].name is given twice")]
    MigrationTwice { index: usize },
    /// A limit's value outside its range: the range and the unit.
    #[error("{}", crate::limits::range_words(*.0))]
    OutOfRange(crate::limits::LimitName),
    /// The retention period outside 1 to 365 days.
    #[error("days is a whole number from 1 to 365")]
    RetentionOutOfRange,
}

/// A member that, when it is there, is a `T` or `null`: `null` is
/// `Some(None)`, a member that is not there is `None`.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `POST /v1/applications`
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateIn {
    name: NameIn,
    pub(super) description: Option<String>,
}

/// The name a body of a creation gives: the Application's name when it is
/// one, else why not (`invalid-name` or `reserved-name`, which are not
/// `malformed`: the body is the JSON asked for). The one reading is
/// [`ApplicationName::new`], made as the body is read.
#[derive(Deserialize)]
#[serde(from = "String")]
struct NameIn(Result<ApplicationName, NameProblem>);

impl From<String> for NameIn {
    fn from(text: String) -> Self {
        Self(ApplicationName::new(&text))
    }
}

/// The Application a creation asks for: its name and its description.
pub(super) struct NewApplication {
    pub name: ApplicationName,
    pub description: Option<String>,
}

impl CreateIn {
    /// The name to create, or the refusal for a text that cannot be one.
    pub(super) fn into_name(self) -> Result<NewApplication, ApiError> {
        match self.name.0 {
            Ok(name) => Ok(NewApplication {
                name,
                description: self.description,
            }),
            Err(NameProblem::Invalid) => Err(ApiError::InvalidName),
            Err(NameProblem::Reserved) => Err(ApiError::ReservedName),
        }
    }
}

pub(super) const CREATE_FORM: &str = r#"{ "name": "<name>", "description": "<text, optional>" }"#;

impl Sends for CreateIn {
    const FORM: &'static str = CREATE_FORM;
}

/// `POST /v1/applications/<name>/versions`
pub(super) const VERSION_FORM: &str = r#"{ "bundle": "<the classic script>", "declared_access": { "resources": { "<name>": { "kind": "postgres" | "storage", "access": "structure|read|write" } }, "secrets": ["<up to 32 distinct Secret names>"] (optional), "jobs": ["<up to 32 distinct Job names>"] (optional) }, "git_commit": "<40 hex characters>", "application_id": <positive integer> (required), "hosted_receipt": "<source receipt>" (required), "migrations": [ { "name": "<1 to 200 letters, digits, _ and ->", "sql": "<the file drizzle-kit generated>" } ] (optional), "structures": { "<a declared Resource>": "sha256:<64 lower-case hex>" } (optional), "static": { "not_found": "handler" | "single-page-application", "files": [ { "path": "<beneath the folder>", "sha256": "<64 lower-case hex>", "size": <bytes> } ] } (optional) }"#;

/// The most migrations a Version holds: the whole history of an Application's
/// migrations is sent each time. Chosen by the agent (ADR 0030): far above
/// what a project has (hundreds), low enough that reading them is bounded.
pub(crate) const MAX_MIGRATIONS: usize = 5_000;

/// The most Resources a Version declares, and so the most `structures` it
/// names: the installation holds at most 1,000 Resources (blackbox/CONTRACT.md,
/// "Resources and Grants in full"). Chosen by the agent (ADR 0030).
pub(crate) const MAX_DECLARED_RESOURCES: usize = 1_000;

/// The most characters a migration's name has.
const MAX_MIGRATION_NAME: usize = 200;

/// A Version's body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionIn {
    bundle: String,
    declared_access: ObjectOnly<DeclaredIn>,
    git_commit: String,
    #[serde(default, deserialize_with = "super::wire::present")]
    pub(super) application_id: Option<i64>,
    #[serde(default, deserialize_with = "super::wire::present")]
    hosted_receipt: Option<String>,
    migrations: Option<AtMost<MAX_MIGRATIONS, ObjectOnly<MigrationIn>>>,
    structures: Option<UniqueMap<MAX_DECLARED_RESOURCES, String>>,
    #[serde(rename = "static", default)]
    static_files: Option<ObjectOnly<StaticIn>>,
}

/// A Version's `static` member: what a path no file answers does, and the
/// files, each sent before the Version. A list over 2,000 is read whole and
/// refused `static-refused` (blackbox/CONTRACT.md, "Static files"): the body
/// is bounded at 16 MiB.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticIn {
    not_found: crate::static_site::NotFound,
    files: AtMost<MAX_STATIC_FILES_READ, ObjectOnly<StaticFileIn>>,
}

/// The most entries of a Version's `static.files` that are read before the
/// list is refused as malformed (chosen by the agent): well past the 2,000 a
/// Version may have, which is refused `static-refused` once the list is read
/// whole, and past what the 16 MiB bound of the body can hold.
const MAX_STATIC_FILES_READ: usize = 200_000;

/// One file of a Version's `static` member.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticFileIn {
    path: String,
    sha256: String,
    size: u64,
}

impl Sends for VersionIn {
    const FORM: &'static str = VERSION_FORM;
}

/// A Version's Declared access: its Resources, by name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeclaredIn {
    resources: UniqueMap<MAX_DECLARED_RESOURCES, ObjectOnly<DeclaredResourceIn>>,
    #[serde(default, deserialize_with = "given")]
    secrets: Option<AtMost<MAX_NAMES, SecretName>>,
    #[serde(default, deserialize_with = "given")]
    jobs: Option<AtMost<MAX_NAMES, JobName>>,
}

/// One Resource a Version declares.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeclaredResourceIn {
    kind: ResourceKind,
    access: AccessLevel,
}

/// A migration of a Version's body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MigrationIn {
    name: String,
    sql: String,
}

fn source_required() -> FormProblem {
    FormProblem::Fixed(
        "application_id and hosted_receipt are required, with a positive application_id and the receipt of a hosted Git push",
    )
}

impl VersionIn {
    /// The Version the installation's API asks for: both verified-source
    /// fields are required. `git_commit` is 40 hex characters, no Storage
    /// Resource is declared with the access `structure`, each of
    /// `structures` is a fingerprint of a database Resource the Version
    /// declares, and `migrations` are named by 1 to 200 ASCII letters,
    /// digits, `_` and `-`, once each, none holding a NUL, which Postgres
    /// cannot take.
    pub(crate) fn into_new(mut self) -> Result<NewVersion, FormProblem> {
        let source = match (self.application_id.take(), self.hosted_receipt.take()) {
            (Some(application_id), Some(receipt))
                if application_id > 0 && crate::hosted_git::publication_id(&receipt) =>
            {
                VersionSource::Hosted {
                    application_id,
                    receipt,
                }
            }
            _ => return Err(source_required()),
        };
        self.into_new_for(source)
    }

    /// The Version the local run asks for: a local Version has no
    /// installation submission and no hosted source.
    pub(crate) fn into_local(mut self) -> Result<NewVersion, FormProblem> {
        match (self.application_id.take(), self.hosted_receipt.take()) {
            (None, None) => self.into_new_for(VersionSource::Local),
            _ => Err(FormProblem::Fixed(
                "a local Version carries neither application_id nor hosted_receipt",
            )),
        }
    }

    fn into_new_for(self, source: VersionSource) -> Result<NewVersion, FormProblem> {
        if self.git_commit.len() != 40 || !self.git_commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FormProblem::Fixed("git_commit is not 40 hex characters"));
        }
        let jobs = self
            .declared_access
            .0
            .jobs
            .map(Names::try_from)
            .transpose()
            .map_err(|_| FormProblem::Fixed("each Job name may appear only once"))?
            .unwrap_or_default();
        let secrets = self
            .declared_access
            .0
            .secrets
            .map(Names::try_from)
            .transpose()
            .map_err(|_| FormProblem::Fixed("each Secret name may appear only once"))?
            .unwrap_or_default();
        let mut resources = BTreeMap::new();
        for (name, ObjectOnly(declared)) in self.declared_access.0.resources.0 {
            let resource = Resource {
                kind: declared.kind,
                access: declared.access,
            };
            if resource.kind == ResourceKind::Storage
                && matches!(resource.access, AccessLevel::Structure)
            {
                return Err(FormProblem::StorageStructure { name });
            }
            resources.insert(name, resource);
        }
        let mut structures = BTreeMap::new();
        for (name, fingerprint) in self.structures.map(|map| map.0).unwrap_or_default() {
            match resources.get(&name) {
                None => {
                    return Err(FormProblem::Fixed(
                        "structures names a Resource the Version does not declare",
                    ));
                }
                Some(resource) if resource.kind == ResourceKind::Storage => {
                    return Err(FormProblem::Fixed(
                        "structures names a Resource declared storage, which has no structure",
                    ));
                }
                Some(_) => {}
            }
            let Ok(fingerprint) = structure::Fingerprint::new(&fingerprint) else {
                return Err(FormProblem::Fixed(
                    "a value of structures is not sha256: and 64 lower-case hex digits",
                ));
            };
            structures.insert(name, fingerprint);
        }
        let mut migrations: Vec<Migration> = Vec::new();
        let mut named = std::collections::BTreeSet::new();
        for (index, ObjectOnly(entry)) in self
            .migrations
            .map(|list| list.0)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let well_named = !entry.name.is_empty()
                && entry.name.len() <= MAX_MIGRATION_NAME
                && entry
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !well_named {
                return Err(FormProblem::MigrationName { index });
            }
            if entry.sql.contains('\0') {
                return Err(FormProblem::MigrationNul { index });
            }
            // A name is at most 200 bytes and a Version holds at most
            // `MAX_MIGRATIONS`: the copy is bounded.
            if !named.insert(entry.name.clone()) {
                return Err(FormProblem::MigrationTwice { index });
            }
            migrations.push(Migration::new(entry.name, entry.sql));
        }
        let static_files = self
            .static_files
            .map(|ObjectOnly(files)| files.into_new())
            .transpose()?;
        Ok(NewVersion {
            bundle: self.bundle,
            declared_access: DeclaredAccess {
                resources,
                secrets,
                jobs,
            },
            git_commit: self.git_commit,
            source,
            migrations,
            structures,
            static_files,
        })
    }
}

impl StaticIn {
    /// The files as the registry takes them: each digest 64 lower-case hex
    /// digits, no path twice.
    fn into_new(self) -> Result<crate::registry::NewStatic, FormProblem> {
        let mut paths = std::collections::HashSet::with_capacity(self.files.0.len());
        let mut files = Vec::with_capacity(self.files.0.len());
        for ObjectOnly(entry) in self.files.0 {
            let Ok(digest) = crate::static_site::Digest::new(&entry.sha256) else {
                return Err(FormProblem::Fixed(
                    "a sha256 of static.files is not 64 lower-case hex digits",
                ));
            };
            if !paths.insert(entry.path.clone()) {
                return Err(FormProblem::Fixed("static.files names a path twice"));
            }
            files.push(crate::static_site::Listed {
                path: entry.path,
                file: crate::static_site::File {
                    digest,
                    size: entry.size,
                },
            });
        }
        Ok(crate::registry::NewStatic {
            not_found: self.not_found,
            files,
        })
    }
}

/// A Version as the local run reads the SDK tooling's. A local Version has
/// no installation submission and no hosted source; `POST
/// /v1/applications/<name>/versions` requires verified hosted source.
pub(crate) fn read_version(body: &[u8]) -> Result<NewVersion, ApiError> {
    ApiJson::<VersionIn>::parse(body)?
        .into_local()
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: VERSION_FORM,
        })
}

/// `POST /v1/resources`
pub(super) const RESOURCE_FORM: &str = r#"{ "name": "<name>", "kind": "postgres" | "storage", "description": "<text>", "owner": "<text>", "contact": "<whom to ask for access>", "connection": { "host": "<host>", "port": <1 to 65535>, "database": "<database>", "read": { "role": "<role>", "password": "<password>" }, "write": { "role": "<role>", "password": "<password>" } (optional), "structure": { "role": "<role>", "password": "<password>" } (optional) } (for kind "postgres"; a Storage Resource has "location": { "backend": "directory", "directory": "<an absolute path beneath the storage root>" } instead of "connection") }"#;

/// A Resource to register, as the body asks.
///
/// The name is the text the body sent: it is checked after the body's other
/// fields (`invalid-name` comes after a body's own refusals), so it becomes a
/// `ResourceName` in the registration handler, once.
pub(super) enum ToRegister {
    Database {
        name: String,
        description: String,
        owner: String,
        contact: String,
        connection: Connection,
    },
    /// A Storage Resource on `directory`, not yet checked.
    Storage {
        name: String,
        description: String,
        owner: String,
        contact: String,
        directory: String,
    },
}

/// A login in a body: its role and its password, which never prints (a
/// `Hidden` shows `<hidden>`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginIn {
    role: String,
    password: crate::hidden::HiddenText,
}

/// A database Resource's connection in the body of a registration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectionIn {
    host: String,
    port: u16,
    database: String,
    read: ObjectOnly<LoginIn>,
    write: Option<ObjectOnly<LoginIn>>,
    structure: Option<ObjectOnly<LoginIn>>,
}

/// A Storage Resource's place in a body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocationIn {
    backend: super::wire::Backend,
    directory: String,
}

/// `PUT /v1/resources/<name>/location`
pub(super) const LOCATION_FORM: &str =
    r#"{ "backend": "directory", "directory": "<an absolute path beneath the storage root>" }"#;

impl Sends for LocationIn {
    const FORM: &'static str = LOCATION_FORM;
}

impl LocationIn {
    /// The directory of the place.
    pub(super) fn directory(self) -> String {
        let super::wire::Backend::Directory = self.backend;
        self.directory
    }
}

/// The body of a registration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterIn {
    name: String,
    kind: ResourceKind,
    description: String,
    owner: String,
    contact: String,
    // Given, they are objects: `null` is no more refused for being there
    // than for being the wrong kind's (a postgres Resource with a
    // `location`, even `null`, was refused).
    #[serde(default, deserialize_with = "given")]
    connection: Option<ObjectOnly<ConnectionIn>>,
    #[serde(default, deserialize_with = "given")]
    location: Option<ObjectOnly<LocationIn>>,
}

impl Sends for RegisterIn {
    const FORM: &'static str = RESOURCE_FORM;
}

/// Whether a text may have line ends among its control characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineEnds {
    Allowed,
    Refused,
}

/// Bounds of a text of a Resource, as "Registering a database, checked:
/// What the fields take" gives them.
/// The text fields of a Resource's body that `text_bounds` checks, each with
/// its own sentence for the refusal.
#[derive(Clone, Copy)]
enum TextField {
    Description,
    Owner,
    Contact,
}

fn text_bounds(
    value: &str,
    min: usize,
    max: usize,
    line_ends: LineEnds,
    field: TextField,
) -> Result<(), FormProblem> {
    if value.len() < min || value.len() > max || value.contains('\0') {
        return Err(FormProblem::Fixed(match field {
            TextField::Description => "description is 2,048 bytes at most, with no NUL",
            TextField::Owner => "owner is 1 to 256 bytes, with no NUL",
            TextField::Contact => "contact is 1 to 256 bytes, with no NUL",
        }));
    }
    if value
        .chars()
        .any(|c| c.is_control() && !(line_ends == LineEnds::Allowed && (c == '\n' || c == '\r')))
    {
        return Err(FormProblem::Fixed(match field {
            TextField::Description => "description has a control character other than a line end",
            TextField::Owner => "owner has a control character",
            TextField::Contact => "contact has a control character",
        }));
    }
    Ok(())
}

/// A text of 1 to `max` bytes with no NUL.
fn bounded(value: &str, min: usize, max: usize, message: &'static str) -> Result<(), FormProblem> {
    if value.len() < min || value.len() > max || value.contains('\0') {
        Err(FormProblem::Fixed(message))
    } else {
        Ok(())
    }
}

const HOST: &str = "connection.host is 1 to 253 bytes, with no NUL";
const DATABASE: &str = "connection.database is 1 to 63 bytes, with no NUL";
const ROLE: &str = "a login's role is 1 to 63 bytes, with no NUL";
const PASSWORD: &str = "a login's password is 1 to 1,024 bytes, with no NUL";

impl RegisterIn {
    /// The Resource the body asks to register, its fields within their
    /// bounds and the members of its kind there and none of the other's.
    pub(super) fn into_register(self) -> Result<ToRegister, FormProblem> {
        text_bounds(
            &self.description,
            0,
            2_048,
            LineEnds::Allowed,
            TextField::Description,
        )?;
        text_bounds(&self.owner, 1, 256, LineEnds::Refused, TextField::Owner)?;
        text_bounds(&self.contact, 1, 256, LineEnds::Refused, TextField::Contact)?;
        match self.kind {
            ResourceKind::Postgres => {
                if self.location.is_some() {
                    return Err(FormProblem::Fixed(
                        "a postgres Resource has connection and no location",
                    ));
                }
            }
            ResourceKind::Storage => {
                if self.connection.is_some() {
                    return Err(FormProblem::Fixed(
                        "a storage Resource has location and no connection",
                    ));
                }
                let ObjectOnly(location) = self.location.ok_or(FormProblem::Fixed(
                    "location is missing: a storage Resource has location { backend: \"directory\", directory }",
                ))?;
                return Ok(ToRegister::Storage {
                    name: self.name,
                    description: self.description,
                    owner: self.owner,
                    contact: self.contact,
                    directory: location.directory,
                });
            }
        }
        let ObjectOnly(connection) = self.connection.ok_or(FormProblem::Fixed(
            "connection is missing: a postgres Resource has a connection",
        ))?;
        let host =
            DatabaseHost::from_owned(connection.host).map_err(|_| FormProblem::Fixed(HOST))?;
        bounded(&connection.database, 1, IDENTIFIER_BYTES, DATABASE)?;
        bounded(&connection.read.0.role, 1, IDENTIFIER_BYTES, ROLE)?;
        bounded(connection.read.0.password.as_str(), 1, 1_024, PASSWORD)?;
        for ObjectOnly(login) in [connection.write.as_ref(), connection.structure.as_ref()]
            .into_iter()
            .flatten()
        {
            bounded(&login.role, 1, IDENTIFIER_BYTES, ROLE)?;
            bounded(login.password.as_str(), 1, 1_024, PASSWORD)?;
        }
        if connection.port == 0 {
            return Err(FormProblem::Fixed(
                "connection.port is not a number from 1 to 65535",
            ));
        }
        let login = |ObjectOnly(login): ObjectOnly<LoginIn>| Login::of(login.role, login.password);
        Ok(ToRegister::Database {
            name: self.name,
            description: self.description,
            owner: self.owner,
            contact: self.contact,
            connection: Connection::new(
                host,
                connection.port,
                connection.database,
                login(connection.read),
                connection.write.map(login),
                connection.structure.map(login),
            ),
        })
    }
}

/// `POST /v1/resources/<name>/grants`
pub(super) const GRANT_FORM: &str = r#"{ "group": "<Group>", "source"?: "directory|platform" | "user": "<user id>" | "email": "<address>" | "everyone": true, "access": "structure|read|write", "confirm"?: "<the Resource's name, for write to everyone only>" }"#;

/// The body of a Grant: one holder, as an entry of a list is read
/// ([`crate::who::EntryIn`]), a level, and the confirmation of `write` to
/// everyone.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GrantIn {
    #[serde(default, deserialize_with = "crate::who::given")]
    user: Option<UserId>,
    /// Text until [`GrantIn::into_grant`]: a Group that breaks the rule is
    /// refused there, in the words of an entry of a list.
    #[serde(default, deserialize_with = "crate::who::given")]
    group: Option<String>,
    #[serde(default, deserialize_with = "crate::who::given")]
    email: Option<String>,
    #[serde(default, deserialize_with = "crate::who::given")]
    everyone: Option<bool>,
    #[serde(default, deserialize_with = "crate::who::given")]
    source: Option<crate::who::Source>,
    access: String,
    #[serde(default, deserialize_with = "crate::who::given")]
    confirm: Option<String>,
}

impl Sends for GrantIn {
    const FORM: &'static str = GRANT_FORM;
}

impl GrantIn {
    /// The holder, the level the Grant gives, and the confirmation (only
    /// with `write` to everyone).
    pub(super) fn into_grant(self) -> Result<GrantAsked, FormProblem> {
        // Read as an entry of a list is: the id, taken by its type's rule
        // already, is handed back as its text (moved, not copied).
        let holder = EntryIn {
            user: self.user.map(UserId::into_string),
            group: self.group,
            email: self.email,
            everyone: self.everyone,
            source: self.source,
        }
        .read(Takes::PeopleAndEveryone)?;
        let level = AccessLevel::of(&self.access).ok_or(FormProblem::Fixed(
            "access is not one of structure, read, write",
        ))?;
        if self.confirm.is_some() && !crate::resources::needs_confirmation(&holder, level) {
            return Err(FormProblem::Fixed(
                "confirm is given only with everyone and access write",
            ));
        }
        Ok(GrantAsked {
            holder,
            level,
            confirm: self.confirm,
        })
    }
}

/// A Grant a body asks for: who holds it, the level it gives, and the
/// name typed to confirm `write` to everyone.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct GrantAsked {
    pub holder: Asked,
    pub level: authz::AccessLevel,
    pub confirm: Option<String>,
}

/// `POST /v1/applications/<name>/go-back`
pub(super) const GO_BACK_FORM: &str =
    r#"{ "from": <the serving Version's number>, "to": <a Version below it, optional> }"#;

/// The body of a go-back.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GoBackIn {
    from: u64,
    to: Option<u64>,
}

impl Sends for GoBackIn {
    const FORM: &'static str = GO_BACK_FORM;
}

impl GoBackIn {
    /// Decode the source first. An omitted or null target requests the
    /// default destination.
    pub(super) fn into_versions(self) -> Result<GoBack, FormProblem> {
        const TARGET: &str =
            "to is not a positive integer below from: only an earlier Version can be gone back to";
        let from = VersionNumber::new(self.from)
            .map_err(|_| FormProblem::Fixed("from is not a positive integer"))?;
        let to = self
            .to
            .map(VersionNumber::new)
            .transpose()
            .map_err(|_| FormProblem::Fixed(TARGET))?;
        GoBack::new(from, to).map_err(|_| FormProblem::Fixed(TARGET))
    }
}

/// `POST /v1/applications/<name>/contributors`
const CONTRIBUTORS_FORM: &str = r#"{ "add": [ { "user": "<user id>" } | { "group": "<Group>", "source"?: "directory|platform" } | { "email": "<address>" }, ... ], "remove": [ ... ] } (each optional, together 1 to 100 entries, no entry in both)"#;

/// `POST /v1/applications/<name>/sharing`
const SHARING_FORM: &str = r#"{ "add": [ { "user": "<user id>" } | { "group": "<Group>", "source"?: "directory|platform" } | { "everyone": true } | { "email": "<address>" }, ... ], "remove": [ ... ] } (each optional, together 1 to 100 entries, no entry in both)"#;

/// What a body of a change of `list` says of how it should be written.
pub(crate) fn list_form(list: List) -> &'static str {
    match list {
        List::Contributors => CONTRIBUTORS_FORM,
        List::SharedWith => SHARING_FORM,
    }
}

/// The most entries one change of a list holds, `add` and `remove`
/// together.
const MAX_ENTRIES_A_CHANGE: usize = 100;

/// The longest a user id, a Group or an email may be, in bytes.
pub(crate) use crate::who::MAX_ENTRY_BYTES;

/// The list a body changes is the Contributors.
pub(super) struct OfContributors;

/// The list a body changes is whom the Application is shared with
/// (`everyone` may be an entry).
pub(super) struct OfSharing;

/// The list a body changes is the administrators' (an address may be
/// kept pending).
pub(super) struct OfAdministrators;

/// The body of a change of a list, of the list `W` names.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, bound = "")]
pub(super) struct ChangeIn<W> {
    #[serde(default, deserialize_with = "given")]
    add: Option<AtMost<MAX_ENTRIES_A_CHANGE, ObjectOnly<EntryIn>>>,
    #[serde(default, deserialize_with = "given")]
    remove: Option<AtMost<MAX_ENTRIES_A_CHANGE, ObjectOnly<EntryIn>>>,
    #[serde(skip)]
    list: std::marker::PhantomData<fn() -> W>,
}

impl Sends for ChangeIn<OfContributors> {
    const FORM: &'static str = CONTRIBUTORS_FORM;
}

impl Sends for ChangeIn<OfSharing> {
    const FORM: &'static str = SHARING_FORM;
}

/// `POST /v1/administrators`
/// The administrators' list takes the entries the Contributors take: one
/// shape, written once.
pub(super) const ADMINISTRATORS_FORM: &str = CONTRIBUTORS_FORM;

impl Sends for ChangeIn<OfAdministrators> {
    const FORM: &'static str = ADMINISTRATORS_FORM;
}

impl From<EntryProblem> for FormProblem {
    fn from(problem: EntryProblem) -> Self {
        match problem {
            EntryProblem::Fixed(text) => Self::Fixed(text),
            EntryProblem::Bounds { member } => Self::EntryBounds { key: member },
            EntryProblem::NotAnAddress => Self::NotAnAddress,
        }
    }
}

/// What a list of an Application takes.
fn takes(list: List) -> Takes {
    match list {
        List::Contributors => Takes::People,
        List::SharedWith => Takes::PeopleAndEveryone,
    }
}

impl<W> ChangeIn<W> {
    /// The change of `list`: `add` and `remove` at least one given, 1 to
    /// [`MAX_ENTRIES_A_CHANGE`] entries in all, none in both (an email
    /// compared letter case ignored).
    pub(super) fn into_change(self, list: List) -> Result<Change, FormProblem> {
        let crate::administrators::Change { add, remove } = self.entries(takes(list))?;
        Ok(Change { list, add, remove })
    }

    /// What is added and what removed, each entry read as a list that
    /// takes `takes` reads it, with the rules of a change (the change of a
    /// list as the administrators' list holds it, the one pair of sides).
    fn entries(self, takes: Takes) -> Result<crate::administrators::Change, FormProblem> {
        let given_any = self.add.is_some() || self.remove.is_some();
        let mut lists: [Vec<Asked>; 2] = [Vec::new(), Vec::new()];
        for ((key, entries), into) in [("add", self.add), ("remove", self.remove)]
            .into_iter()
            .zip(&mut lists)
        {
            let entries = entries.map(|list| list.0).unwrap_or_default();
            if entries.len() > MAX_ENTRIES_A_CHANGE {
                return Err(FormProblem::TooManyEntries);
            }
            for (index, ObjectOnly(entry)) in entries.into_iter().enumerate() {
                into.push(entry.read(takes).map_err(|inner| FormProblem::Entry {
                    list: key,
                    index,
                    inner: Box::new(inner.into()),
                })?);
            }
        }
        let [add, remove] = lists;
        if !given_any {
            return Err(FormProblem::Fixed("neither add nor remove is given"));
        }
        let count = add.len().saturating_add(remove.len());
        if count == 0 {
            return Err(FormProblem::Fixed("no entry is given"));
        }
        if count > MAX_ENTRIES_A_CHANGE {
            return Err(FormProblem::TooManyEntries);
        }
        if add.iter().any(|a| remove.iter().any(|r| a.same(r))) {
            return Err(FormProblem::Fixed(
                "the same entry is both in add and in remove",
            ));
        }
        Ok(crate::administrators::Change { add, remove })
    }
}

impl ChangeIn<OfAdministrators> {
    /// The change of the administrators' list, with the rules of a change
    /// of the Contributors (an address must be one: it may be kept).
    pub(super) fn into_administrators_change(
        self,
    ) -> Result<crate::administrators::Change, FormProblem> {
        self.entries(Takes::Administrators)
    }
}

/// The list a body changes is a Group of the platform's members (people
/// only).
pub(super) struct OfMembers;

/// `POST /v1/groups/<name>/members`
pub(super) const MEMBERS_FORM: &str = r#"{ "add": [ { "user": "<user id>" } | { "email": "<address>" }, ... ], "remove": [ ... ] } (each optional, together 1 to 100 entries, no entry in both)"#;

impl Sends for ChangeIn<OfMembers> {
    const FORM: &'static str = MEMBERS_FORM;
}

impl ChangeIn<OfMembers> {
    /// The change of a Group of the platform's members, with the rules of
    /// a change of the Contributors; a member is a person.
    pub(super) fn into_members_change(self) -> Result<crate::administrators::Change, FormProblem> {
        self.entries(Takes::Members)
    }
}

/// `POST /v1/groups`
pub(super) const GROUP_FORM: &str = r#"{ "name": "<1 to 256 bytes, no control character>", "description"?: "<at most 1024 bytes, no control character but a line end>" }"#;

/// The body that makes a Group of the platform: what the API reads and
/// the tool writes.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GroupIn {
    pub(crate) name: String,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) description: Option<String>,
}

impl Sends for GroupIn {
    const FORM: &'static str = GROUP_FORM;
}

/// A Group of the platform a body asks to make.
pub(crate) struct GroupAsked {
    pub name: crate::resource_name::Group,
    pub description: crate::platform_groups::Description,
}

/// The words of a name that is no Group's.
const NOT_A_GROUP_NAME: &str = "name is not a Group's name: 1 to 256 bytes, no control character";

/// The words of a description that is none.
const NOT_A_DESCRIPTION: &str =
    "description is more than 1024 bytes, or holds a control character other than a line end";

impl GroupIn {
    /// Its name and description, each by its rule.
    pub(super) fn read(self) -> Result<GroupAsked, FormProblem> {
        let name = crate::resource_name::Group::from_owned(self.name)
            .map_err(|_| FormProblem::Fixed(NOT_A_GROUP_NAME))?;
        let description =
            crate::platform_groups::Description::from_owned(self.description.unwrap_or_default())
                .map_err(|_| FormProblem::Fixed(NOT_A_DESCRIPTION))?;
        Ok(GroupAsked { name, description })
    }
}

/// `POST /v1/groups/<name>`
pub(super) const DESCRIBE_FORM: &str =
    r#"{ "description": "<at most 1024 bytes, no control character but a line end>" }"#;

/// The body that describes a Group of the platform again: what the API
/// reads and the tool writes.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DescribeIn {
    pub(crate) description: String,
}

impl Sends for DescribeIn {
    const FORM: &'static str = DESCRIBE_FORM;
}

impl DescribeIn {
    /// The description, by its rule.
    pub(super) fn read(self) -> Result<crate::platform_groups::Description, FormProblem> {
        crate::platform_groups::Description::from_owned(self.description)
            .map_err(|_| FormProblem::Fixed(NOT_A_DESCRIPTION))
    }
}

/// `PUT /v1/limits/<name>`
pub(super) const LIMIT_FORM: &str = r#"{ "value": N }, N a whole number in the limit's range"#;

/// The body that sets a limit: what the API reads and the tool writes. The
/// whole number is serde's `u64`: a fraction, a number with an exponent
/// (`5e0`), a negative one, a text and `null` are refused by the type; a `+`
/// is no JSON.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LimitIn {
    pub(crate) value: u64,
}

impl Sends for LimitIn {
    const FORM: &'static str = LIMIT_FORM;
}

impl LimitIn {
    /// The value, in the range of `name` (the one constructor).
    pub(super) fn read(
        self,
        name: crate::limits::LimitName,
    ) -> Result<crate::limits::LimitValue, FormProblem> {
        crate::limits::LimitValue::new(name, self.value)
            .map_err(|out| FormProblem::OutOfRange(out.name))
    }
}

/// `PUT /v1/retention`
pub(super) const RETENTION_FORM: &str = r#"{ "days": N }, days is a whole number from 1 to 365"#;

/// The body that sets the retention period: what the API reads and the tool
/// writes. The whole number is serde's `u64`: a fraction, a number with an
/// exponent (`5e0`), a negative one, a text and `null` are refused by the
/// type; a `+` is no JSON.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionIn {
    pub(crate) days: u64,
}

impl Sends for RetentionIn {
    const FORM: &'static str = RETENTION_FORM;
}

impl RetentionIn {
    /// The period, from 1 to 365 days (the one constructor).
    pub(super) fn read(self) -> Result<crate::retention::Days, FormProblem> {
        crate::retention::Days::new(self.days).map_err(|_| FormProblem::RetentionOutOfRange)
    }
}

/// `PATCH /v1/resources/<name>`
pub(super) const PATCH_FORM: &str =
    r#"{ "description"?: "<text>", "owner"?: "<text>", "contact"?: "<text>" } (at least one)"#;

/// The body of a change of a Resource's texts.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PatchIn {
    #[serde(default, deserialize_with = "given")]
    description: Option<String>,
    #[serde(default, deserialize_with = "given")]
    owner: Option<String>,
    #[serde(default, deserialize_with = "given")]
    contact: Option<String>,
}

impl Sends for PatchIn {
    const FORM: &'static str = PATCH_FORM;
}

impl PatchIn {
    /// At least one of the three, each as a registration takes it.
    pub(super) fn into_change(self) -> Result<TextChange, FormProblem> {
        if let Some(text) = &self.description {
            text_bounds(text, 0, 2_048, LineEnds::Allowed, TextField::Description)?;
        }
        if let Some(text) = &self.owner {
            text_bounds(text, 1, 256, LineEnds::Refused, TextField::Owner)?;
        }
        if let Some(text) = &self.contact {
            text_bounds(text, 1, 256, LineEnds::Refused, TextField::Contact)?;
        }
        TextChange::new(self.description, self.owner, self.contact).ok_or(FormProblem::Fixed(
            "at least one of description, owner or contact is needed",
        ))
    }
}

/// `PUT /v1/resources/<name>/connection`
pub(super) const LOGINS_FORM: &str = r#"{ "host"?: "<host>", "port"?: <1 to 65535>, "database"?: "<database>", "read"?: { "role", "password" }, "write"?: { "role", "password" } | null, "structure"?: { "role", "password" } | null } (at least one)"#;

/// The body of a replacement of a Resource's logins.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoginsIn {
    #[serde(default, deserialize_with = "given")]
    host: Option<String>,
    #[serde(default, deserialize_with = "given")]
    port: Option<u16>,
    #[serde(default, deserialize_with = "given")]
    database: Option<String>,
    #[serde(default, deserialize_with = "given")]
    read: Option<ObjectOnly<LoginIn>>,
    #[serde(default, deserialize_with = "nullable")]
    write: Option<Option<ObjectOnly<LoginIn>>>,
    #[serde(default, deserialize_with = "nullable")]
    structure: Option<Option<ObjectOnly<LoginIn>>>,
}

impl Sends for LoginsIn {
    const FORM: &'static str = LOGINS_FORM;
}

impl LoginsIn {
    /// The members given, each within its bounds, at least one.
    pub(super) fn into_change(self) -> Result<LoginsChange, FormProblem> {
        const HOST: &str = "host is 1 to 253 bytes, with no NUL";
        const DATABASE: &str = "database is 1 to 63 bytes, with no NUL";
        let login = |ObjectOnly(login): ObjectOnly<LoginIn>| -> Result<Login, FormProblem> {
            bounded(&login.role, 1, IDENTIFIER_BYTES, ROLE)?;
            bounded(login.password.as_str(), 1, 1_024, PASSWORD)?;
            Ok(Login::of(login.role, login.password))
        };
        let host = self
            .host
            .map(DatabaseHost::from_owned)
            .transpose()
            .map_err(|_| FormProblem::Fixed(HOST))?;
        if self.port == Some(0) {
            return Err(FormProblem::Fixed("port is not a number from 1 to 65535"));
        }
        if let Some(database) = &self.database {
            bounded(database, 1, IDENTIFIER_BYTES, DATABASE)?;
        }
        LoginsChange::new(
            host,
            self.port,
            self.database,
            self.read.map(login).transpose()?,
            self.write
                .map(|given| given.map(login).transpose())
                .transpose()?,
            self.structure
                .map(|given| given.map(login).transpose())
                .transpose()?,
        )
        .ok_or(FormProblem::Fixed(
            "at least one member of the connection must be given",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::error::{ApiError, BodyProblem};
    use crate::api::extract::NoMembers;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn version(rest: &str) -> Result<NewVersion, String> {
        let body = format!(r#"{{"bundle":"x","git_commit":"{COMMIT}",{rest}}}"#);
        read_version(body.as_bytes()).map_err(|e| ApiError::answer(&e).status.to_string())
    }

    fn said<T: serde::de::DeserializeOwned + Sends>(body: &str) -> Option<String> {
        ApiJson::<T>::parse(body.as_bytes()).err().map(|e| match e {
            ApiError::Malformed { problem, .. } => format!("{problem:?}"),
            other => format!("{other}"),
        })
    }

    fn invalid(result: Result<NewVersion, ApiError>) -> String {
        match result {
            Err(ApiError::Invalid { problem, .. }) => problem.to_string(),
            Err(other) => format!("{other}"),
            Ok(_) => "taken".to_owned(),
        }
    }

    fn declared(resources: &str) -> String {
        format!(r#""declared_access":{{"resources":{resources}}}"#)
    }

    #[test]
    fn a_creation_body_gives_its_name_as_the_application_name_and_the_refusals_stay_as_they_were() {
        let said = |body: &str| {
            ApiJson::<CreateIn>::parse(body.as_bytes()).map(|b| {
                b.into_name()
                    .map(|asked| asked.name.into_string())
                    .map_err(|e| e.reason().word())
            })
        };
        assert_eq!(
            said(r#"{"name":"incident-board"}"#).ok(),
            Some(Ok("incident-board".to_owned()))
        );
        for (name, reason) in [
            ("A", "invalid-name"),
            ("", "invalid-name"),
            ("a_b", "invalid-name"),
            ("-a", "invalid-name"),
            ("xn--a", "invalid-name"),
            ("api", "reserved-name"),
            ("admin", "reserved-name"),
            ("www", "reserved-name"),
        ] {
            assert_eq!(
                said(&format!(r#"{{"name":"{name}"}}"#)).ok(),
                Some(Err(reason)),
                "{name}"
            );
        }
        // Not a text at all is the body that is not the JSON asked for.
        assert!(said(r#"{"name":5}"#).is_err());
        assert!(said(r#"{}"#).is_err());
    }

    #[test]
    fn a_body_is_an_object_with_each_member_once_and_no_member_it_does_not_have() {
        assert!(ApiJson::<CreateIn>::parse(br#"{"name":"a"}"#).is_ok());
        assert!(ApiJson::<CreateIn>::parse(br#"{"name":"a","description":null}"#).is_ok());
        for body in [
            &br#"["a"]"#[..],
            br#"{"name":"a","name":"b"}"#,
            br#"{"name":5}"#,
            br#"{}"#,
            br#"{"name":"a","other":[1]}"#,
            b"{\"name\":\"\xff\"}",
        ] {
            assert!(
                ApiJson::<CreateIn>::parse(body).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        assert!(said::<NoMembers>(r#"{"a":1}"#).is_some());
    }

    #[test]
    fn a_version_is_refused_for_what_it_declares_and_never_decided_by_the_last_of_two() {
        let resources = declared(r#"{"r":{"kind":"postgres","access":"read"}}"#);
        assert!(version(&resources).is_ok());
        for rest in [
            r#""x":1"#.to_owned(),
            r#""declared_access":[{"resources":{}}]"#.to_owned(),
            declared(r#"{"r":["postgres","read"]}"#),
            declared(
                r#"{"r":{"kind":"postgres","access":"read"},"r":{"kind":"postgres","access":"write"}}"#,
            ),
            format!("{resources},\"extra\":1"),
        ] {
            assert!(version(&rest).is_err(), "{rest}");
        }
        let bad_commit = format!(r#"{{"bundle":"x","git_commit":"abc",{resources}}}"#);
        assert_eq!(
            invalid(read_version(bad_commit.as_bytes())),
            "git_commit is not 40 hex characters"
        );
        let storage = declared(r#"{"r":{"kind":"storage","access":"structure"}}"#);
        assert_eq!(
            invalid(read_version(
                format!(r#"{{"bundle":"x","git_commit":"{COMMIT}",{storage}}}"#).as_bytes()
            )),
            "the Resource \"r\" is declared storage, whose access is read or write, not structure"
        );
        let with = |extra: &str| {
            invalid(read_version(
                format!(r#"{{"bundle":"x","git_commit":"{COMMIT}",{resources},{extra}}}"#)
                    .as_bytes(),
            ))
        };
        assert_eq!(
            with(r#""structures":{"other":"sha256:x"}"#),
            "structures names a Resource the Version does not declare"
        );
        assert_eq!(
            with(r#""structures":{"r":"x"}"#),
            "a value of structures is not sha256: and 64 lower-case hex digits"
        );
        assert_eq!(
            with(r#""migrations":[{"name":"a","sql":"s"},{"name":"b c","sql":"s"}]"#),
            "migrations[1].name is not 1 to 200 letters, digits, _ and -"
        );
        assert_eq!(
            with(r#""migrations":[{"name":"a","sql":"s\u0000"}]"#),
            "migrations[0].sql holds a NUL character"
        );
        assert_eq!(
            with(r#""migrations":[{"name":"a","sql":"s"},{"name":"a","sql":"t"}]"#),
            "migrations[1].name is given twice"
        );
        assert!(
            version(&format!(
                "{resources},\"migrations\":null,\"structures\":null"
            ))
            .is_ok()
        );
    }

    #[test]
    fn a_grant_and_a_go_back_are_checked_after_they_are_read() {
        let read = |body: &str| {
            ApiJson::<GrantIn>::parse(body.as_bytes())
                .map(|g| g.into_grant().map_err(|p| p.to_string()))
        };
        assert!(read("{}").is_err());
        assert_eq!(
            read(r#"{"group":"","access":"read"}"#).ok(),
            Some(Err(
                "group is not 1 to 256 bytes without control characters".to_owned()
            ))
        );
        assert_eq!(
            read(r#"{"group":"g","access":"x"}"#).ok(),
            Some(Err("access is not one of structure, read, write".to_owned()))
        );
        let back = |body: &str| {
            ApiJson::<GoBackIn>::parse(body.as_bytes())
                .map(|b| b.into_versions().map_err(|p| p.to_string()))
        };
        assert!(back(r#"{"from":-1}"#).is_err());
        assert!(back(r#"{"from":3,"to":"x"}"#).is_err());
        assert_eq!(
            back(r#"{"from":0}"#).ok(),
            Some(Err("from is not a positive integer".to_owned()))
        );
        let below =
            "to is not a positive integer below from: only an earlier Version can be gone back to";
        assert_eq!(
            back(r#"{"from":3,"to":3}"#).ok(),
            Some(Err(below.to_owned()))
        );
        let numbers = back(r#"{"from":3}"#).ok().and_then(Result::ok);
        assert_eq!(
            numbers.map(|back| (back.from().get(), back.to().map(VersionNumber::get))),
            Some((3, Some(2)))
        );
        // The first Version has none before it.
        let first = back(r#"{"from":1}"#).ok().and_then(Result::ok);
        assert_eq!(first.map(|back| back.to()), Some(None));
    }

    #[test]
    fn an_address_in_add_and_in_remove_of_a_groups_members_is_the_same_person_whatever_its_letter_case()
     {
        // Read before anything is resolved, as the `DELETE` beside it
        // compares: letter case ignored. So `A@x.example` added and
        // `a@x.example` removed never reach the comparison of the
        // resolved entries, which is exact.
        let read = |body: &str| {
            ApiJson::<ChangeIn<OfMembers>>::parse(body.as_bytes())
                .map(|c| {
                    c.into_members_change()
                        .map(|_| ())
                        .map_err(|p| p.to_string())
                })
                .ok()
        };
        assert_eq!(
            read(r#"{"add":[{"email":"A@x.example"}],"remove":[{"email":"a@x.example"}]}"#),
            Some(Err("the same entry is both in add and in remove".to_owned()))
        );
        assert_eq!(
            read(r#"{"add":[{"email":"a@x.example"}],"remove":[{"email":"b@x.example"}]}"#),
            Some(Ok(()))
        );
    }

    #[test]
    fn a_change_is_counted_and_checked_entry_by_entry() {
        let read = |body: &str, list: List| {
            ApiJson::<ChangeIn<OfSharing>>::parse(body.as_bytes())
                .map(|c| c.into_change(list).map(|_| ()).map_err(|p| p.to_string()))
        };
        let shared = |body: &str| read(body, List::SharedWith).ok();
        assert_eq!(
            shared("{}"),
            Some(Err("neither add nor remove is given".to_owned()))
        );
        assert_eq!(
            shared(r#"{"add":[]}"#),
            Some(Err("no entry is given".to_owned()))
        );
        assert!(read(r#"{"add":5}"#, List::SharedWith).is_err());
        assert!(read(r#"{"add":null}"#, List::SharedWith).is_err());
        assert!(read(r#"{"add":[{"user":null}]}"#, List::SharedWith).is_err());
        let many = format!("[{}]", vec![r#"{"user":"u"}"#; 101].join(","));
        // The element past 100 is refused while the array is read, with the
        // refusal of the count (`400` `malformed`, as the count's was).
        assert!(matches!(
            ApiJson::<ChangeIn<OfSharing>>::parse(format!(r#"{{"add":{many}}}"#).as_bytes()),
            Err(ApiError::Malformed {
                problem: BodyProblem::TooMany { most: 100, .. },
                ..
            })
        ));
        // Past 100 in all is the count's, as before.
        let fifty = format!("[{}]", vec![r#"{"user":"u"}"#; 51].join(","));
        assert_eq!(
            shared(&format!(r#"{{"add":{fifty},"remove":{fifty}}}"#)),
            Some(Err("more than 100 entries in one request".to_owned()))
        );
        assert_eq!(
            shared(r#"{"add":[{"user":"u"}],"remove":[{"user":"u"}]}"#),
            Some(Err("the same entry is both in add and in remove".to_owned()))
        );
        assert_eq!(
            shared(r#"{"add":[{"email":"A@x.example"}],"remove":[{"email":"a@X.example"}]}"#),
            Some(Err("the same entry is both in add and in remove".to_owned()))
        );
        assert_eq!(
            shared(r#"{"remove":[{"group":""}]}"#),
            Some(Err(
                "remove[0]: group is not 1 to 256 bytes without control characters".to_owned()
            ))
        );
        assert_eq!(
            shared(r#"{"add":[{"everyone":false}]}"#),
            Some(Err("add[0]: everyone is not true".to_owned()))
        );
        assert_eq!(
            read(r#"{"add":[{"everyone":true}]}"#, List::Contributors).ok(),
            Some(Err(
                "add[0]: everyone cannot be a Contributor: name a person or a Group".to_owned()
            ))
        );
        assert_eq!(
            shared(r#"{"add":[{}]}"#),
            Some(Err(
                "add[0]: an entry names nothing: give user, group, email or everyone".to_owned()
            ))
        );
        assert_eq!(
            shared(r#"{"add":[{"user":"u","group":"g"}]}"#),
            Some(Err(
                "add[0]: an entry names more than one thing: give one of user, group, email, everyone"
                    .to_owned()
            ))
        );
        assert!(
            read(r#"{"add":[{"everyone":true}]}"#, List::SharedWith)
                .is_ok_and(|change| change.is_ok())
        );
    }

    #[test]
    fn the_texts_and_logins_of_a_resource_are_checked_and_never_repeated() {
        let patch = |body: &str| {
            ApiJson::<PatchIn>::parse(body.as_bytes()).map(|p| {
                p.into_change()
                    .map(|c| c.fields())
                    .map_err(|p| p.to_string())
            })
        };
        assert_eq!(
            patch("{}").ok(),
            Some(Err(
                "at least one of description, owner or contact is needed".to_owned()
            ))
        );
        assert!(patch(r#"{"owner":1}"#).is_err());
        assert!(patch(r#"{"owner":null}"#).is_err());
        assert_eq!(
            patch(r#"{"owner":"a\u0001"}"#).ok(),
            Some(Err("owner has a control character".to_owned()))
        );
        assert_eq!(patch(r#"{"owner":"a"}"#).ok(), Some(Ok(vec!["owner"])));
        let logins = |body: &str| {
            ApiJson::<LoginsIn>::parse(body.as_bytes()).map(|l| {
                l.into_change()
                    .map(|c| c.sample_members())
                    .map_err(|p| p.to_string())
            })
        };
        assert_eq!(
            logins("{}").ok(),
            Some(Err(
                "at least one member of the connection must be given".to_owned()
            ))
        );
        assert_eq!(
            logins(r#"{"port":0}"#).ok(),
            Some(Err("port is not a number from 1 to 65535".to_owned()))
        );
        assert!(logins(r#"{"read":null}"#).is_err());
        assert_eq!(
            logins(r#"{"write":null,"host":"h"}"#).ok(),
            Some(Ok(vec!["host", "write"]))
        );
        // A password of a wrong type is named by its place and never printed.
        for body in [
            r#"{"read":{"role":"r","password":7}}"#,
            r#"{"read":{"role":"r","password":"secret-password","x":1}}"#,
            r#"{"read":{"role":"secret-role","password":["secret-password"]}}"#,
        ] {
            let said = match ApiJson::<LoginsIn>::parse(body.as_bytes()) {
                Err(error) => format!("{error:?} {}", ApiError::answer(&error).status),
                Ok(_) => String::new(),
            };
            assert!(!said.contains("secret"), "{said}");
            let message = ApiJson::<LoginsIn>::parse(body.as_bytes())
                .err()
                .map(|error| String::from_utf8_lossy(&error.answer().body).into_owned())
                .unwrap_or_default();
            assert!(message.contains("read."), "{message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }

    #[test]
    fn a_registration_is_checked_by_its_kind() {
        let register = |body: &str| {
            ApiJson::<RegisterIn>::parse(body.as_bytes())
                .map(|r| r.into_register().map(|_| ()).map_err(|p| p.to_string()))
        };
        let texts = r#""name":"d","description":"d","owner":"o","contact":"c""#;
        let connection = r#""connection":{"host":"h","port":5432,"database":"d","read":{"role":"r","password":"p"}}"#;
        assert_eq!(
            register(&format!(r#"{{{texts},"kind":"postgres",{connection}}}"#)).ok(),
            Some(Ok(()))
        );
        assert_eq!(
            register(&format!(r#"{{{texts},"kind":"postgres"}}"#)).ok(),
            Some(Err(
                "connection is missing: a postgres Resource has a connection".to_owned()
            ))
        );
        assert!(register(&format!(r#"{{{texts},"kind":"redis"}}"#)).is_err());
        assert_eq!(
            register(&format!(r#"{{{texts},"kind":"storage",{connection}}}"#)).ok(),
            Some(Err(
                "a storage Resource has location and no connection".to_owned()
            ))
        );
        assert_eq!(
            register(&format!(
                r#"{{{texts},"kind":"storage","location":{{"backend":"directory","directory":"/a"}}}}"#
            ))
            .ok(),
            Some(Ok(()))
        );
        assert!(
            register(&format!(
                r#"{{{texts},"kind":"storage","location":{{"backend":"s3","directory":"/a"}}}}"#
            ))
            .is_err()
        );
    }

    #[test]
    fn the_lists_and_maps_of_a_version_are_bounded_while_they_are_read() {
        let version = |declared: &str, tail: &str| {
            format!(
                r#"{{"bundle":"b","git_commit":"{}","declared_access":{{"resources":{{{declared}}}}}{tail}}}"#,
                "a".repeat(40)
            )
        };
        let resources = |n: usize| {
            (0..n)
                .map(|i| format!(r#""r{i}":{{"kind":"postgres","access":"read"}}"#))
                .collect::<Vec<_>>()
                .join(",")
        };
        let parse = |body: String| ApiJson::<VersionIn>::parse(body.as_bytes()).map(|_| ());
        let too_many = |result: Result<(), ApiError>| {
            matches!(
                result,
                Err(ApiError::Malformed {
                    problem: BodyProblem::TooMany { .. },
                    ..
                })
            )
        };
        assert!(parse(version(&resources(MAX_DECLARED_RESOURCES), "")).is_ok());
        assert!(too_many(parse(version(
            &resources(MAX_DECLARED_RESOURCES + 1),
            ""
        ))));
        let structures = |n: usize| {
            let list: Vec<String> = (0..n).map(|i| format!(r#""r{i}":"x""#)).collect();
            format!(r#","structures":{{{}}}"#, list.join(","))
        };
        assert!(parse(version("", &structures(MAX_DECLARED_RESOURCES))).is_ok());
        assert!(too_many(parse(version(
            "",
            &structures(MAX_DECLARED_RESOURCES + 1)
        ))));
        let migrations = |n: usize| {
            let list: Vec<String> = (0..n)
                .map(|i| format!(r#"{{"name":"m{i}","sql":""}}"#))
                .collect();
            format!(r#","migrations":[{}]"#, list.join(","))
        };
        assert!(parse(version("", &migrations(MAX_MIGRATIONS))).is_ok());
        assert!(too_many(parse(version(
            "",
            &migrations(MAX_MIGRATIONS + 1)
        ))));
    }
}
