//! `vibe admin administrators`, `add` and `remove` (blackbox/CONTRACT.md,
//! "The administrators' list, and Group information that is missing: The
//! tool"): `GET` and `POST /v1/administrators`, by a Platform administrator.
//!
//! What names an entry (`--user`, `--email`, `--group`) is read before
//! anything is asked: a value that could be none of its kind is exit code
//! `2`. With `--json` the API's answer is printed as it is; in words, one
//! line an entry, every text of the installation's through [`Theirs`].

use bytes::Bytes;
use hyper::{Method, StatusCode};

use super::argument::Rejected;
use super::client::Reply;
use super::credential_file::Kept;
use super::theirs::Theirs;
use super::{Done, Ending, Exit, Output, call, not_success, shaped, signed_in};
use crate::administrators::{AddedBy, ChangedView, ListView};
use crate::answer::RefusalReason;
use crate::api::wire::{ChangeBody, EntryBody};
use crate::api_path::ApiPath;
use crate::open::Open;
use crate::resources::Group;
use crate::user::UserId;
use crate::who::{Address, Asked, EntryView, Named};

/// `vibe admin administrators`.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AdministratorsArgs {
    #[command(subcommand)]
    pub command: Option<AdministratorsCommand>,
    #[command(flatten)]
    pub output: Output,
}

/// What `vibe admin administrators` changes.
#[derive(clap::Subcommand)]
pub enum AdministratorsCommand {
    /// Add people, addresses and Groups to the administrators' list: from
    /// the next request on, they are Platform administrators.
    Add(WhoArgs),
    /// Take entries off the list: from the next request on, they are no
    /// longer Platform administrators (unless a Group on the list still
    /// makes them one).
    Remove(WhoArgs),
}

/// The entries a command names, by kind, each in the order given.
#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("entries")
        .args(["user", "email", "group", "platform_group"])
        .required(true)
        .multiple(true)
))]
pub struct WhoArgs {
    /// A person, by their user id (vibe whoami shows it).
    #[arg(long, value_name = "ID", value_parser = user_id)]
    pub user: Vec<UserId>,
    /// A person, by their email address: someone who has not signed in yet
    /// is kept by the address until they do.
    #[arg(long, value_name = "ADDRESS", value_parser = address)]
    pub email: Vec<Address>,
    /// A Group of the company's sign-in: its members are Platform
    /// administrators.
    #[arg(long, value_name = "GROUP", value_parser = group)]
    pub group: Vec<Group>,
    /// A Group of the platform (vibe groups lists them): its members are
    /// Platform administrators.
    #[arg(long = "platform-group", value_name = "NAME", value_parser = group)]
    pub platform_group: Vec<Group>,
    #[command(flatten)]
    pub output: Output,
}

impl AdministratorsArgs {
    pub(super) fn json(&self) -> bool {
        match &self.command {
            None => self.output.json,
            Some(AdministratorsCommand::Add(args) | AdministratorsCommand::Remove(args)) => {
                args.output.json
            }
        }
    }
}

impl WhoArgs {
    /// The entries as the API takes them: the ids, then the Groups, then
    /// the addresses, each in the order of the command line (chosen by the
    /// agent).
    fn entries(&self) -> Vec<EntryBody> {
        let users = self
            .user
            .iter()
            .map(|id| EntryBody::User(id.as_str().to_owned()));
        let groups = self
            .group
            .iter()
            .map(|group| EntryBody::Group(group.as_str().to_owned()));
        let platform = self
            .platform_group
            .iter()
            .map(|group| EntryBody::platform_group(group.as_str()));
        let emails = self
            .email
            .iter()
            .map(|address| EntryBody::Email(address.as_str().to_owned()));
        users.chain(groups).chain(platform).chain(emails).collect()
    }

    /// The entries as `vibe setup administrator` adds them, in the same
    /// order. Copied from the command line once, off any request's path.
    pub fn asked(&self) -> Vec<Asked> {
        let users = self
            .user
            .iter()
            .map(|id| Asked::Entry(Named::User(id.clone())));
        let groups = self
            .group
            .iter()
            .map(|group| Asked::Entry(Named::Group(group.clone())));
        let platform = self
            .platform_group
            .iter()
            .map(|group| Asked::Entry(Named::PlatformGroup(group.clone())));
        let emails = self
            .email
            .iter()
            .map(|address| Asked::Email(address.as_str().to_owned()));
        users.chain(groups).chain(platform).chain(emails).collect()
    }

    /// Whether `--json` was given.
    pub fn json(&self) -> bool {
        self.output.json
    }
}

/// A user id: 1 to 256 bytes without control characters.
pub(super) fn user_id(text: &str) -> Result<UserId, Rejected> {
    UserId::new(text)
        .map_err(|_| Rejected::Fixed("not a user id: 1 to 256 bytes without control characters"))
}

/// A Group: 1 to 256 bytes without control characters.
pub(super) fn group(text: &str) -> Result<Group, Rejected> {
    Group::new(text)
        .map_err(|_| Rejected::Fixed("not a Group: 1 to 256 bytes without control characters"))
}

/// An email address: exactly one `@`, something on each side of it.
pub(super) fn address(text: &str) -> Result<Address, Rejected> {
    Address::new(text).map_err(|_| {
        Rejected::Fixed(
            "not an email address: 1 to 256 bytes without control characters, with exactly one @ and something on each side of it",
        )
    })
}

/// The refusals that are the person's to act on (exit code `3`); every
/// other refusal of the list is a failure (`1`).
const REFUSED: [RefusalReason; 4] = [
    RefusalReason::NotAnAdministrator,
    RefusalReason::AmbiguousEmail,
    RefusalReason::LastAdministrator,
    RefusalReason::UnknownGroup,
];

fn refused(kept: &Kept, reply: &Reply) -> Ending {
    let mut ending = not_success(kept.at(), reply);
    let listed = REFUSED.iter().any(|reason| ending.refused_for(*reason));
    if ending.code == Exit::Refused.number() && !listed {
        ending.code = Exit::Failed.number();
    }
    // The API's refusal is printed as it came, with what it names beside
    // its reason (`entries`, `entry`): "The API's refusals keep their
    // reasons".
    if let Some(json) = &reply.json
        && super::refusal(reply).is_some_and(|said| !said.message.is_empty())
    {
        let text = format!("{}\n", ending.message.words());
        ending.detail = Some(Box::new(Done {
            json: json.clone(),
            text,
        }));
    }
    ending
}

/// `vibe admin administrators [add|remove]`.
pub(super) async fn administrators(args: &AdministratorsArgs) -> Result<Done, Ending> {
    match &args.command {
        None => list().await,
        Some(AdministratorsCommand::Add(who)) => change(Side::Add, who).await,
        Some(AdministratorsCommand::Remove(who)) => change(Side::Remove, who).await,
    }
}

async fn list() -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer = call(
        &kept,
        Method::GET,
        &ApiPath::Administrators.target(),
        None,
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| refused(&kept, &reply))?;
    let page: ListView<'static> = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if page.administrators.is_empty() {
        say!(
            words,
            "The administrators' list is empty: add the first with `vibe admin administrators add`."
        );
    }
    for entry in &page.administrators {
        say!(words, "{}", entry_line(entry));
    }
    Ok(Done::of(&page, words)?)
}

/// The administrators' list of an answer that holds it (`PUT /v1/oidc`'s),
/// none when it is not one.
#[derive(Default, serde::Deserialize)]
pub(super) struct Listed {
    #[serde(default)]
    pub administrators: Vec<EntryView<'static>>,
}

/// Which way a change goes.
#[derive(Clone, Copy)]
enum Side {
    Add,
    Remove,
}

async fn change(side: Side, who: &WhoArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let entries = who.entries();
    let body = match side {
        Side::Add => ChangeBody {
            add: Some(entries),
            remove: None,
        },
        Side::Remove => ChangeBody {
            add: None,
            remove: Some(entries),
        },
    };
    let answer = call(
        &kept,
        Method::POST,
        &ApiPath::Administrators.target(),
        Some(Bytes::from(Open::from_typed(&body)?.compact())),
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| refused(&kept, &reply))?;
    let after: ChangedView<'static> = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if after.added.is_empty() && after.removed.is_empty() {
        say!(
            words,
            "Nothing changed: the list was so already for everything asked."
        );
    }
    if !after.added.is_empty() {
        say!(words, "Added to the administrators:");
        for entry in &after.added {
            say!(words, "  {}", entry_words(entry));
        }
    }
    if !after.removed.is_empty() {
        say!(words, "Removed from the administrators:");
        for entry in &after.removed {
            say!(words, "  {}", entry_words(entry));
        }
    }
    say!(words, "The administrators now:");
    for entry in &after.administrators {
        say!(words, "  {}", entry_line(entry));
    }
    Ok(Done::of(&after, words)?)
}

/// Whom an entry names, in words: a person by their name, address and id;
/// a Group as a Group; a pending address with "has not signed in yet".
pub(super) fn entry_words(entry: &EntryView<'_>) -> String {
    let entry = &entry.holder;
    let text = |text: Option<&std::borrow::Cow<'_, str>>| text.map(|text| Theirs::from(&**text));
    if let Some(id) = entry.named.user.as_ref().map(|id| Theirs::from(&**id)) {
        let name = text(entry.name.as_ref().and_then(Option::as_ref));
        let email = text(entry.email.as_ref().and_then(Option::as_ref));
        return match (name, email) {
            (Some(name), Some(email)) => format!("{name}, {email} ({id})"),
            (Some(name), None) => format!("{name} ({id})"),
            (None, Some(email)) => format!("{email} ({id})"),
            (None, None) => id.to_string(),
        };
    }
    if let Some(group) = entry.named.group.as_ref() {
        return format!(
            "group {}",
            super::group_words(
                group,
                entry.named.source,
                entry.display_name.as_ref().and_then(Option::as_deref)
            )
        );
    }
    if entry.named.pending == Some(true)
        && let Some(address) = text(entry.email.as_ref().and_then(Option::as_ref))
    {
        return format!("{address} (has not signed in yet)");
    }
    "an entry this tool does not know".to_owned()
}

/// One line of the list: whom the entry names, who added it and when.
pub(super) fn entry_line(entry: &EntryView<'_>) -> String {
    let by = match AddedBy::of(&entry.added_by) {
        Some(AddedBy::SetupCredential) => "the setup credential".to_owned(),
        Some(AddedBy::Host) => "a command on the host".to_owned(),
        Some(AddedBy::Upgrade) => "the upgrade".to_owned(),
        None => Theirs::from(&*entry.added_by).to_string(),
    };
    format!(
        "{}   added by {by} on {}",
        entry_words(entry),
        entry.added_at.day()
    )
}
