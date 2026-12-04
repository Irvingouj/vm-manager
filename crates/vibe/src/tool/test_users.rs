//! The test Users file, `vibe.dev.json` (blackbox/CONTRACT.md, "The local
//! loop: The test Users file"): read and checked ([`read`]), and the
//! Builder's own Grant copied into it by a pull ([`TestUsersFile::copy_grant`]).
//!
//! The file is kept as it was read, every key in its order, keys the tool
//! does not know included ([`Json`]), so that what a pull writes back is the
//! file with only the Builder's User and Grant changed. What the tool reads
//! of it is read as types ([`FileShape`]), each member an
//! [`open::Member`] so that a refusal names the member that is wrong.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};

use super::{Ending, Exit};
use crate::limits::{LimitName, LimitSet, LimitValue};
use crate::open::{self, ObjectOnly, Open};
use crate::resources::{Group, ResourceName};
use crate::user::UserId;
use authz::AccessLevel;

/// The file's name in the project.
pub const FILE: &str = "vibe.dev.json";

/// The largest file read; past it the file is refused.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The User a pull adds, and the Group it is in.
pub const BUILDER: &str = "builder";

/// The member of the file that lists its Grants. Its own name, not a word
/// of `who::PendingList` (the log's name of a list), whose `grants` it
/// happens to spell.
const GRANTS_MEMBER: &str = "grants";

/// A JSON value with every object's keys in the order they were read.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Json>),
    Object(Vec<Member>),
}

/// One member of an object: its name (the JSON key) and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub name: String,
    pub value: Json,
}

impl Member {
    fn new(key: &str, value: Json) -> Self {
        Self {
            name: key.to_owned(),
            value,
        }
    }
}

impl Json {
    /// The member `key` of an object, to be changed: the one place the tree
    /// is entered by a name, and only to write (what is read of the file is
    /// read as the types below, [`FileShape`]).
    fn member_mut(&mut self, key: &str) -> Option<&mut Json> {
        match self {
            Self::Object(entries) => entries
                .iter_mut()
                .find(|m| m.name == key)
                .map(|m| &mut m.value),
            _ => None,
        }
    }

    fn text(text: &str) -> Self {
        Self::String(text.to_owned())
    }
}

// By hand (with `Serialize` below, and counted in `structure_json.rs`
// `HAND_SERDE`): the tree a pull writes back keeps every object's members in
// the order the person wrote them. `serde_json::Value` sorts them (the
// program does not turn on `preserve_order`, which would change the order of
// every `Value` it writes), and no derive reads a map into an ordered list.
impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Json;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Json, E> {
        Ok(Json::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Json, E> {
        Ok(Json::Number(v.into()))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Json, E> {
        Ok(Json::Number(v.into()))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Json, E> {
        serde_json::Number::from_f64(v)
            .map(Json::Number)
            .ok_or_else(|| E::custom("a number JSON cannot hold"))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Json, E> {
        Ok(Json::text(v))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Json, E> {
        Ok(Json::String(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Json::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        let mut entries: Vec<Member> = Vec::new();
        while let Some((key, value)) = map.next_entry::<String, Json>()? {
            // A key given twice: the last one counts, as JSON readers take it.
            match entries.iter_mut().find(|m| m.name == key) {
                Some(entry) => entry.value = value,
                None => entries.push(Member { name: key, value }),
            }
        }
        Ok(Json::Object(entries))
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(v) => serializer.serialize_bool(*v),
            Self::Number(v) => v.serialize(serializer),
            Self::String(v) => serializer.serialize_str(v),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for member in entries {
                    map.serialize_entry(&member.name, &member.value)?;
                }
                map.end()
            }
        }
    }
}

/// A test User of the file.
pub struct TestUser {
    pub id: UserId,
    pub groups: Vec<Group>,
    /// `displayName`, when the file gives one.
    pub display_name: Option<String>,
    pub email: Option<String>,
}

/// A Grant of the file.
pub struct TestGrant {
    pub group: Group,
    pub resource: ResourceName,
    pub access: AccessLevel,
}

/// The file, as read and checked.
pub struct TestUsersFile {
    /// The whole file, as it was read.
    pub whole: Json,
    pub users: Vec<TestUser>,
    pub grants: Vec<TestGrant>,
    /// `outbound.hosts`: the hosts a local call may go to, as entries of
    /// the list.
    pub outbound_hosts: Vec<String>,
    /// `outbound.private`: the ranges the local run opens, as given.
    pub outbound_private: Vec<String>,
    /// `limits`: the limits the local run's requests have, the defaults
    /// where the file names none (blackbox/CONTRACT.md, "Limits per
    /// request: The local run").
    pub limits: LimitSet,
}

/// The file of `project`: `None` when it is not there, else the file as
/// read and checked, or `test-users-file` saying what is wrong where.
/// `command` is named in the message.
pub fn read(project: &Path, command: &str) -> Result<Option<TestUsersFile>, Ending> {
    let path = project.join(FILE);
    let opened = match File::open(&path) {
        Ok(opened) => opened,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(wrong(&format!("cannot be read ({error})"), command));
        }
    };
    let mut bytes = Vec::new();
    opened
        .take(MAX_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| wrong(&format!("cannot be read ({error})"), command))?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
        return Err(wrong(
            &format!("is larger than {} MiB", MAX_FILE_BYTES / (1024 * 1024)),
            command,
        ));
    }
    let whole: Json = crate::open::read_any(&bytes)
        .map_err(|error| wrong(&format!("is not JSON ({error})"), command))?;
    checked(whole)
        .map(Some)
        .map_err(|problem| wrong(&problem.to_string(), command))
}

/// The file's text as a new project has it, read (the template's).
pub fn as_new() -> Result<TestUsersFile, Ending> {
    let whole: Json = crate::open::read_any_str(super::template::NEW_TEST_USERS).map_err(|_| {
        Ending::new(
            Exit::Failed,
            "tool-failed",
            "the template's vibe.dev.json is not JSON".to_owned(),
        )
    })?;
    checked(whole).map_err(|problem| Ending::new(Exit::Failed, "tool-failed", problem.to_string()))
}

/// `test-users-file`, saying what is wrong.
fn wrong(what: &str, command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "test-users-file",
        format!(
            "{FILE} {what}. It holds the project's test Users and their Grants: {{ \"users\": [ {{ \"id\", \"displayName\", \"email\", \"groups\": [...] }} ], \"grants\": [ {{ \"group\", \"resource\", \"access\": \"structure\" | \"read\" | \"write\" }} ] }}. Correct it, then run {command} again"
        ),
    )
}

/// What is wrong with the file's content, and where: the words that follow
/// the file's name in `test-users-file`.
#[derive(Debug, thiserror::Error)]
enum FileProblem {
    /// A fixed sentence.
    #[error("{0}")]
    Fixed(&'static str),
    #[error("has users[{index}] that is not an object")]
    UserNotAnObject { index: usize },
    #[error("has users[{index}] without an `id`")]
    UserWithoutId { index: usize },
    #[error("has users[{index}].id that is not 1 to 256 bytes of text without control characters")]
    UserIdNotAName { index: usize },
    #[error("has two Users of the id {id}")]
    TwoUsers { id: String },
    #[error(
        "has users[{index}] ({id}) without `groups`: it is required (a list, which may be empty)"
    )]
    UserWithoutGroups { index: usize, id: String },
    #[error("has users[{index}].groups ({id}) that is not a list")]
    GroupsNotAList { index: usize, id: String },
    #[error(
        "has users[{index}].groups[{group}] ({id}) that is not a group: 1 to 256 bytes of text without control characters"
    )]
    NotAGroup {
        index: usize,
        group: usize,
        id: String,
    },
    #[error("has users[{index}].{key} ({id}) that is not text")]
    UserFieldNotText {
        index: usize,
        key: &'static str,
        id: String,
    },
    #[error("has grants[{index}] that is not an object")]
    GrantNotAnObject { index: usize },
    #[error("has grants[{index}] without a `group`")]
    GrantWithoutGroup { index: usize },
    #[error(
        "has grants[{index}].group that is not a group: 1 to 256 bytes of text without control characters"
    )]
    GrantGroupNotAGroup { index: usize },
    #[error("has grants[{index}] without a `resource`")]
    GrantWithoutResource { index: usize },
    #[error(
        "has grants[{index}].resource that is not a Resource's name: 1 to 63 lower-case letters, digits and underscores, starting with a letter"
    )]
    GrantResourceNotAName { index: usize },
    #[error("has grants[{index}] without an `access`")]
    GrantWithoutAccess { index: usize },
    #[error("has grants[{index}].access that is not \"structure\", \"read\" or \"write\"")]
    GrantAccessNotKnown { index: usize },
    #[error(
        "has two Grants of the group {group} on the Resource {resource}: a group has at most one Grant on a Resource"
    )]
    TwoGrants { group: String, resource: String },
    #[error("has `outbound.{key}` that is not a list of text")]
    OutboundNotAList { key: &'static str },
    #[error("has `outbound.{key}` with more than {most} entries")]
    OutboundTooMany { key: &'static str, most: usize },
    #[error("has `outbound.{key}[{index}]` that is not text")]
    OutboundItemNotText { key: &'static str, index: usize },
    #[error("has `outbound.hosts[{index}]` that is not a host the list takes ({})", crate::outbound::problem_words(*.problem))]
    OutboundNotAHost {
        index: usize,
        problem: crate::outbound::EntryProblem,
    },
    #[error("has `outbound.private` that is not a list of ranges ({0})")]
    OutboundNotRanges(crate::outbound::PrivateProblem),
    #[error(
        "has `limits` that is not an object of limits and whole numbers: the limits are {}",
        LimitName::listed()
    )]
    LimitsNotAnObject,
    #[error(
        "has `limits.{name}` that is no limit's name: the limits are {}",
        LimitName::listed()
    )]
    NoSuchLimit { name: String },
    #[error("has `limits.{}` that is not in its range: {}", .0.word(), crate::limits::range_words(*.0))]
    LimitOutOfRange(LimitName),
}

/// The file as it is read to be checked: every member that the file's words
/// name, each an [`open::Member`] so that a member that is there and of the
/// wrong type is told from one that is not there, and the refusal names it
/// where it is. Members the tool does not know are passed over here and kept
/// in the tree ([`Json`]).
#[derive(Deserialize)]
struct FileShape {
    #[serde(default)]
    users: open::Member<Vec<open::Member<ObjectOnly<UserShape>>>>,
    #[serde(default)]
    grants: open::Member<Vec<open::Member<ObjectOnly<GrantShape>>>>,
    #[serde(default)]
    outbound: open::Member<ObjectOnly<OutboundShape>>,
    #[serde(default)]
    limits: open::Member<ObjectOnly<BTreeMap<String, open::Member<u64>>>>,
}

/// A User of `users`, as read to be checked.
#[derive(Deserialize)]
struct UserShape {
    #[serde(default)]
    id: open::Member<UserId>,
    #[serde(default)]
    groups: open::Member<Vec<open::Member<Group>>>,
    #[serde(default, rename = "displayName")]
    display_name: open::Member<String>,
    #[serde(default)]
    email: open::Member<String>,
}

/// A Grant of `grants`, as read to be checked. `access` is read as text and
/// its word by [`AccessLevel::of`]: the enum's derived reader would also take
/// `{"read": null}`, which the file refuses.
#[derive(Deserialize)]
struct GrantShape {
    #[serde(default)]
    group: open::Member<Group>,
    #[serde(default)]
    resource: open::Member<ResourceName>,
    #[serde(default)]
    access: open::Member<String>,
}

/// `outbound` of the file, as read to be checked.
#[derive(Deserialize)]
struct OutboundShape {
    #[serde(default)]
    hosts: open::Member<Vec<open::Member<String>>>,
    #[serde(default)]
    private: open::Member<Vec<open::Member<String>>>,
}

/// The file checked: what is wrong where, else the Users and Grants. The
/// tree is read again as [`FileShape`] (a member given twice is the last
/// one there too, as the tree keeps it).
fn checked(whole: Json) -> Result<TestUsersFile, FileProblem> {
    let file: FileShape = Open::from_typed(&whole)
        .ok()
        .and_then(|open| open.to_object().ok())
        .ok_or(FileProblem::Fixed("is not a JSON object"))?;
    let users = match file.users {
        open::Member::Absent => {
            return Err(FileProblem::Fixed(
                "has no `users`: it is required (a list, which may be empty)",
            ));
        }
        open::Member::Is(users) => users,
        open::Member::Other(_) => {
            return Err(FileProblem::Fixed("has `users` that is not a list"));
        }
    };
    let mut read_users = Vec::with_capacity(users.len());
    let mut ids = BTreeSet::new();
    for (index, user) in users.into_iter().enumerate() {
        let Some(ObjectOnly(user)) = user.into_is() else {
            return Err(FileProblem::UserNotAnObject { index });
        };
        let id = match user.id {
            open::Member::Absent => return Err(FileProblem::UserWithoutId { index }),
            open::Member::Is(id) => id,
            open::Member::Other(_) => return Err(FileProblem::UserIdNotAName { index }),
        };
        if !ids.insert(id.clone()) {
            return Err(FileProblem::TwoUsers {
                id: id.into_string(),
            });
        }
        let groups = match user.groups {
            open::Member::Absent => {
                return Err(FileProblem::UserWithoutGroups {
                    index,
                    id: id.into_string(),
                });
            }
            open::Member::Is(groups) => groups,
            open::Member::Other(_) => {
                return Err(FileProblem::GroupsNotAList {
                    index,
                    id: id.into_string(),
                });
            }
        };
        let mut read_groups = Vec::with_capacity(groups.len());
        for (g, group) in groups.into_iter().enumerate() {
            let Some(group) = group.into_is() else {
                return Err(FileProblem::NotAGroup {
                    index,
                    group: g,
                    id: id.into_string(),
                });
            };
            read_groups.push(group);
        }
        let text_of = |key: &'static str, member: open::Member<String>| match member {
            open::Member::Is(text) => Ok(Some(text)),
            open::Member::Absent => Ok(None),
            open::Member::Other(_) => Err(FileProblem::UserFieldNotText {
                index,
                key,
                id: id.as_str().to_owned(),
            }),
        };
        let display_name = text_of("displayName", user.display_name)?;
        let email = text_of("email", user.email)?;
        read_users.push(TestUser {
            id,
            groups: read_groups,
            display_name,
            email,
        });
    }
    let grants = match file.grants {
        open::Member::Absent => Vec::new(),
        open::Member::Is(grants) => grants,
        open::Member::Other(_) => {
            return Err(FileProblem::Fixed("has `grants` that is not a list"));
        }
    };
    let mut read_grants = Vec::with_capacity(grants.len());
    let mut pairs = BTreeSet::new();
    for (index, grant) in grants.into_iter().enumerate() {
        let Some(ObjectOnly(grant)) = grant.into_is() else {
            return Err(FileProblem::GrantNotAnObject { index });
        };
        let group = match grant.group {
            open::Member::Absent => return Err(FileProblem::GrantWithoutGroup { index }),
            open::Member::Is(group) => group,
            open::Member::Other(_) => return Err(FileProblem::GrantGroupNotAGroup { index }),
        };
        let resource = match grant.resource {
            open::Member::Absent => return Err(FileProblem::GrantWithoutResource { index }),
            open::Member::Is(resource) => resource,
            open::Member::Other(_) => {
                return Err(FileProblem::GrantResourceNotAName { index });
            }
        };
        let access = match grant.access {
            open::Member::Absent => return Err(FileProblem::GrantWithoutAccess { index }),
            open::Member::Is(word) => AccessLevel::of(&word),
            open::Member::Other(_) => None,
        };
        let Some(access) = access else {
            return Err(FileProblem::GrantAccessNotKnown { index });
        };
        if !pairs.insert((group.clone(), resource.clone())) {
            return Err(FileProblem::TwoGrants {
                group: group.into_string(),
                resource: resource.into_string(),
            });
        }
        read_grants.push(TestGrant {
            group,
            resource,
            access,
        });
    }
    let Outbound { hosts, private } = outbound_of(file.outbound)?;
    let limits = limits_of(file.limits)?;
    Ok(TestUsersFile {
        whole,
        users: read_users,
        grants: read_grants,
        outbound_hosts: hosts,
        outbound_private: private,
        limits,
    })
}

/// `limits` of the file: `{ "<name>": <whole number>, ... }`, optional, each
/// name a limit's and each value in its range (the one table,
/// crate::limits); the defaults for the rest.
fn limits_of(
    value: open::Member<ObjectOnly<BTreeMap<String, open::Member<u64>>>>,
) -> Result<LimitSet, FileProblem> {
    let given = match value {
        open::Member::Absent => return Ok(LimitSet::DEFAULTS),
        open::Member::Is(ObjectOnly(given)) => given,
        open::Member::Other(_) => return Err(FileProblem::LimitsNotAnObject),
    };
    let mut set = LimitSet::DEFAULTS;
    for (name, value) in given {
        let Some(limit) = LimitName::of(&name) else {
            return Err(FileProblem::NoSuchLimit { name });
        };
        let value = value
            .into_is()
            .and_then(|number| LimitValue::new(limit, number).ok())
            .ok_or(FileProblem::LimitOutOfRange(limit))?;
        set = set.with(value);
    }
    Ok(set)
}

/// `outbound` of the file (blackbox/CONTRACT.md, "Outbound calls: The local
/// run"): `{ "hosts": [entries], "private": [ranges] }`, both optional, at
/// most 1,000 entries and 16 ranges, each as the list and the option take
/// them. What is wrong, where.
fn outbound_of(value: open::Member<ObjectOnly<OutboundShape>>) -> Result<Outbound, FileProblem> {
    let value = match value {
        open::Member::Absent => {
            return Ok(Outbound {
                hosts: Vec::new(),
                private: Vec::new(),
            });
        }
        open::Member::Is(ObjectOnly(value)) => value,
        open::Member::Other(_) => {
            return Err(FileProblem::Fixed(
                "has `outbound` that is not an object: { \"hosts\": [...], \"private\": [...] }",
            ));
        }
    };
    let list = |key: &'static str,
                member: open::Member<Vec<open::Member<String>>>,
                most: usize|
     -> Result<Vec<String>, FileProblem> {
        let items = match member {
            open::Member::Absent => return Ok(Vec::new()),
            open::Member::Is(items) => items,
            open::Member::Other(_) => return Err(FileProblem::OutboundNotAList { key }),
        };
        if items.len() > most {
            return Err(FileProblem::OutboundTooMany { key, most });
        }
        let mut texts = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            match item.into_is() {
                Some(text) => texts.push(text),
                None => return Err(FileProblem::OutboundItemNotText { key, index }),
            }
        }
        Ok(texts)
    };
    let hosts = list("hosts", value.hosts, crate::outbound::MOST)?;
    for (index, host) in hosts.iter().enumerate() {
        if let Err(problem) = crate::outbound::Entry::parse(host) {
            return Err(FileProblem::OutboundNotAHost { index, problem });
        }
    }
    let private = list("private", value.private, 16)?;
    if let Err(problem) = crate::outbound::PrivateRanges::parse(&private) {
        return Err(FileProblem::OutboundNotRanges(problem));
    }
    Ok(Outbound { hosts, private })
}

/// What `outbound` of the file holds: its hosts and its private ranges, as
/// written.
struct Outbound {
    hosts: Vec<String>,
    private: Vec<String>,
}

impl TestUsersFile {
    /// Copies the Builder's own Grant on `resource`, at `access`, into the
    /// file: the User `builder` there (kept as it is, in the Group
    /// `builder`), and the Grant of the Group `builder` on `resource`
    /// replaced or added. Whether anything changed.
    ///
    /// What is there is found in the Users and Grants as read ([`checked`]
    /// read every entry of `users` and `grants`, so the n-th of each is the
    /// n-th of the tree's list); the tree is entered only to write, and the
    /// Users and Grants are kept as the tree is.
    pub fn copy_grant(&mut self, resource: &ResourceName, access: AccessLevel) -> bool {
        let Json::Object(entries) = &mut self.whole else {
            return false;
        };
        let mut changed = false;
        if !entries.iter().any(|m| m.name == "users") {
            entries.push(Member::new("users", Json::Array(Vec::new())));
            changed = true;
        }
        if !entries.iter().any(|m| m.name == GRANTS_MEMBER) {
            entries.push(Member::new(GRANTS_MEMBER, Json::Array(Vec::new())));
            changed = true;
        }
        let Ok(builder) = Group::new(BUILDER) else {
            return changed;
        };
        let at = self.users.iter().position(|u| u.id.as_str() == BUILDER);
        if let Some(Json::Array(users)) = self.whole.member_mut("users") {
            match at {
                Some(at) => {
                    if let Some(user) = self.users.get_mut(at)
                        && !user.groups.contains(&builder)
                        && let Some(Json::Array(groups)) =
                            users.get_mut(at).and_then(|u| u.member_mut("groups"))
                    {
                        groups.push(Json::text(BUILDER));
                        user.groups.push(builder.clone());
                        changed = true;
                    }
                }
                None if let Ok(id) = UserId::new(BUILDER) => {
                    let display_name = "The Builder (your own access)";
                    let email = "builder@example.com";
                    users.push(Json::Object(vec![
                        Member::new("id", Json::text(BUILDER)),
                        Member::new("displayName", Json::text(display_name)),
                        Member::new("email", Json::text(email)),
                        Member::new("groups", Json::Array(vec![Json::text(BUILDER)])),
                    ]));
                    self.users.push(TestUser {
                        id,
                        groups: vec![builder.clone()],
                        display_name: Some(display_name.to_owned()),
                        email: Some(email.to_owned()),
                    });
                    changed = true;
                }
                None => {}
            }
        }
        let at = self
            .grants
            .iter()
            .position(|g| g.group == builder && &g.resource == resource);
        if let Some(Json::Array(grants)) = self.whole.member_mut(GRANTS_MEMBER) {
            match at {
                Some(at) => {
                    if let Some(grant) = self.grants.get_mut(at)
                        && grant.access != access
                        && let Some(level) = grants.get_mut(at).and_then(|g| g.member_mut("access"))
                    {
                        *level = Json::text(access.word());
                        grant.access = access;
                        changed = true;
                    }
                }
                None => {
                    grants.push(Json::Object(vec![
                        Member::new("group", Json::text(BUILDER)),
                        Member::new("resource", Json::text(resource.as_str())),
                        Member::new("access", Json::text(access.word())),
                    ]));
                    self.grants.push(TestGrant {
                        group: builder,
                        resource: resource.clone(),
                        access,
                    });
                    changed = true;
                }
            }
        }
        changed
    }

    /// The file's text: two spaces a level, a line end at the end.
    pub fn text(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut text = serde_json::to_vec_pretty(&self.whole)?;
        text.push(b'\n');
        Ok(text)
    }

    /// The User of `id`.
    pub fn user(&self, id: &str) -> Option<&TestUser> {
        self.users.iter().find(|u| u.id.as_str() == id)
    }
}

#[cfg(test)]
mod tests {
    use super::{Json, checked};

    fn words(text: &str) -> String {
        let whole: Json = serde_json::from_str(text).unwrap_or(Json::Null);
        checked(whole)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    }

    /// Each sentence is the one the HEAD `checked` returned as a `String`.
    #[test]
    fn each_problem_is_the_sentence_it_was() {
        let long = "a".repeat(257);
        let cases: Vec<(String, String)> = vec![
            ("[]".into(), "is not a JSON object".into()),
            ("{}".into(), "has no `users`: it is required (a list, which may be empty)".into()),
            (r#"{"users":1}"#.into(), "has `users` that is not a list".into()),
            (r#"{"users":[1]}"#.into(), "has users[0] that is not an object".into()),
            (r#"{"users":[{}]}"#.into(), "has users[0] without an `id`".into()),
            (format!(r#"{{"users":[{{"id":"{long}"}}]}}"#), "has users[0].id that is not 1 to 256 bytes of text without control characters".into()),
            (r#"{"users":[{"id":"a","groups":[]},{"id":"a","groups":[]}]}"#.into(), "has two Users of the id a".into()),
            (r#"{"users":[{"id":"a"}]}"#.into(), "has users[0] (a) without `groups`: it is required (a list, which may be empty)".into()),
            (r#"{"users":[{"id":"a","groups":1}]}"#.into(), "has users[0].groups (a) that is not a list".into()),
            (r#"{"users":[{"id":"a","groups":[1]}]}"#.into(), "has users[0].groups[0] (a) that is not a group: 1 to 256 bytes of text without control characters".into()),
            (r#"{"users":[{"id":"a","groups":[],"email":1}]}"#.into(), "has users[0].email (a) that is not text".into()),
            (r#"{"users":[],"grants":1}"#.into(), "has `grants` that is not a list".into()),
            (r#"{"users":[],"grants":[1]}"#.into(), "has grants[0] that is not an object".into()),
            (r#"{"users":[],"grants":[{}]}"#.into(), "has grants[0] without a `group`".into()),
            (r#"{"users":[],"grants":[{"group":1}]}"#.into(), "has grants[0].group that is not a group: 1 to 256 bytes of text without control characters".into()),
            (r#"{"users":[],"grants":[{"group":"g"}]}"#.into(), "has grants[0] without a `resource`".into()),
            (r#"{"users":[],"grants":[{"group":"g","resource":"A"}]}"#.into(), "has grants[0].resource that is not a Resource's name: 1 to 63 lower-case letters, digits and underscores, starting with a letter".into()),
            (r#"{"users":[],"grants":[{"group":"g","resource":"r"}]}"#.into(), "has grants[0] without an `access`".into()),
            (r#"{"users":[],"grants":[{"group":"g","resource":"r","access":"x"}]}"#.into(), "has grants[0].access that is not \"structure\", \"read\" or \"write\"".into()),
            (r#"{"users":[],"grants":[{"group":"g","resource":"r","access":"read"},{"group":"g","resource":"r","access":"read"}]}"#.into(), "has two Grants of the group g on the Resource r: a group has at most one Grant on a Resource".into()),
            (r#"{"users":[],"outbound":1}"#.into(), "has `outbound` that is not an object: { \"hosts\": [...], \"private\": [...] }".into()),
            (r#"{"users":[],"outbound":{"hosts":1}}"#.into(), "has `outbound.hosts` that is not a list of text".into()),
            (r#"{"users":[],"outbound":{"private":[1]}}"#.into(), "has `outbound.private[0]` that is not text".into()),
            (r#"{"users":[],"outbound":{"hosts":["a.example.com:x"]}}"#.into(), "has `outbound.hosts[0]` that is not a host the list takes (the port is not a number from 1 to 65535: an entry is a host — a name such as api.example.com, a name with a port such as api.example.com:8443, a wildcard such as *.example.com, or an address such as 203.0.113.7 or [2001:db8::7], with or without a port)".into()),
        ];
        for (text, expected) in cases {
            assert_eq!(words(&text), expected, "{text}");
        }
    }

    #[test]
    fn too_many_outbound_entries_and_a_bad_range_keep_their_words() {
        let many = vec!["\"a.example.com\""; crate::outbound::MOST + 1].join(",");
        assert_eq!(
            words(&format!(
                r#"{{"users":[],"outbound":{{"hosts":[{many}]}}}}"#
            )),
            format!(
                "has `outbound.hosts` with more than {} entries",
                crate::outbound::MOST
            )
        );
        let ranges = vec!["\"10.0.0.0/8\""; 17].join(",");
        assert_eq!(
            words(&format!(
                r#"{{"users":[],"outbound":{{"private":[{ranges}]}}}}"#
            )),
            "has `outbound.private` with more than 16 entries"
        );
        let refused = words(r#"{"users":[],"outbound":{"private":["nope"]}}"#);
        assert!(refused.starts_with("has `outbound.private` that is not a list of ranges ("));
    }
}
