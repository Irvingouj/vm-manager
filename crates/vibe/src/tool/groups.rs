//! `vibe groups`, every User's, and `vibe admin group create | show |
//! describe | members add | members remove | remove`, a Platform
//! administrator's (blackbox/CONTRACT.md, "Groups of the platform: The
//! tool"): `/v1/groups` and its paths. With `--json` the API's answer is
//! printed as it is; in words, every text of the installation's through
//! [`Theirs`].

use bytes::Bytes;
use hyper::{Method, StatusCode};

use super::admin::send_signed_in;
use super::administrators::{address, entry_words, group, user_id};
use super::theirs::Theirs;
use super::{Done, Ending, Exit, Output, call, get_signed_in, not_success, shaped, signed_in};
use crate::api::wire::{ChangeBody, EntryBody};
use crate::api::{DescribeIn, GroupIn};
use crate::api_path::ApiPath;
use crate::groups::{GroupView, ListView, MembersChangedView, NamedBy, RemovedView};
use crate::open::Open;
use crate::resources::Group;
use crate::user::UserId;
use crate::who::Address;

/// `vibe admin group`.
#[derive(clap::Args)]
pub struct GroupArgs {
    #[command(subcommand)]
    pub command: GroupCommand,
}

/// What `vibe admin group` does.
#[derive(clap::Subcommand)]
pub enum GroupCommand {
    /// Make a Group of the platform, with no member.
    Create(CreateArgs),
    /// A Group of the platform: its description, its members, and every
    /// entry that names it.
    Show(NameArgs),
    /// Change a Group of the platform's description.
    Describe(DescribeArgs),
    /// Add people to a Group of the platform, or take them out: from the
    /// next request on, what the Group holds is theirs, or no longer.
    Members(MembersArgs),
    /// Remove a Group of the platform, and with it every Grant, sharing,
    /// Contributors' entry and administrators' entry that names it.
    Remove(RemoveArgs),
}

/// `vibe admin group create <name> [--description <text>]`.
#[derive(clap::Args)]
pub struct CreateArgs {
    /// Its name: 1 to 256 bytes, no control character.
    #[arg(value_parser = group)]
    pub name: Group,
    /// What it is for: at most 1,024 bytes.
    #[arg(long)]
    pub description: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

/// A command that names one Group of the platform.
#[derive(clap::Args)]
pub struct NameArgs {
    #[arg(value_parser = group)]
    pub name: Group,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin group describe <name> --description <text>`.
#[derive(clap::Args)]
pub struct DescribeArgs {
    #[arg(value_parser = group)]
    pub name: Group,
    /// What it is for: at most 1,024 bytes; empty for none.
    #[arg(long)]
    pub description: String,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin group members`.
#[derive(clap::Args)]
pub struct MembersArgs {
    #[command(subcommand)]
    pub command: MembersCommand,
}

/// Which way the members change.
#[derive(clap::Subcommand)]
pub enum MembersCommand {
    /// Add people to the Group.
    Add(MembersChangeArgs),
    /// Take people out of the Group.
    Remove(MembersChangeArgs),
}

/// The Group and the people a change of members names.
#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("people")
        .args(["user", "email"])
        .required(true)
        .multiple(true)
))]
pub struct MembersChangeArgs {
    #[arg(value_parser = group)]
    pub name: Group,
    /// A person, by their user id (vibe whoami shows it).
    #[arg(long, value_name = "ID", value_parser = user_id)]
    pub user: Vec<UserId>,
    /// A person, by their email address: someone who has not signed in yet
    /// is kept by the address until they do.
    #[arg(long, value_name = "ADDRESS", value_parser = address)]
    pub email: Vec<Address>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin group remove <name> --yes`.
#[derive(clap::Args)]
pub struct RemoveArgs {
    #[arg(value_parser = group)]
    pub name: Group,
    /// Remove it: without this, nothing is asked.
    #[arg(long, action = clap::ArgAction::Count)]
    pub yes: u8,
    #[command(flatten)]
    pub output: Output,
}

impl GroupArgs {
    pub(super) fn json(&self) -> bool {
        match &self.command {
            GroupCommand::Create(args) => args.output.json,
            GroupCommand::Show(args) => args.output.json,
            GroupCommand::Describe(args) => args.output.json,
            GroupCommand::Members(args) => match &args.command {
                MembersCommand::Add(args) | MembersCommand::Remove(args) => args.output.json,
            },
            GroupCommand::Remove(args) => args.output.json,
        }
    }
}

/// Which way a change of members goes.
#[derive(Clone, Copy)]
enum Side {
    Add,
    Remove,
}

/// `vibe admin group ...`.
pub(super) async fn group_command(args: &GroupArgs) -> Result<Done, Ending> {
    match &args.command {
        GroupCommand::Create(args) => create(args).await,
        GroupCommand::Show(args) => show(args).await,
        GroupCommand::Describe(args) => describe(args).await,
        GroupCommand::Members(args) => match &args.command {
            MembersCommand::Add(args) => members(Side::Add, args).await,
            MembersCommand::Remove(args) => members(Side::Remove, args).await,
        },
        GroupCommand::Remove(args) => remove(args).await,
    }
}

/// `vibe groups`: every Group of the platform, by name.
pub(super) async fn list() -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer = get_signed_in(&kept, &ApiPath::Groups.target()).await?;
    let list: ListView<'static> = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if list.groups.is_empty() {
        say!(
            words,
            "No Group of the platform yet: a Platform administrator makes one with vibe admin group create <name>. Groups from the company's directory are named where access is given, and are not listed here."
        );
    }
    for listed in &list.groups {
        let name = Theirs::from(&*listed.name);
        if listed.description.is_empty() {
            say!(words, "{name}");
        } else {
            say!(words, "{name}  {}", Theirs::from(&*listed.description));
        }
    }
    Ok(Done::of(&list, words)?)
}

/// A Group in words: its name and description, its members, and what
/// names it.
fn group_in_words(words: &mut String, group: &GroupView<'_>) {
    say!(
        words,
        "{} (a Group of the platform)",
        Theirs::from(&*group.name)
    );
    if !group.description.is_empty() {
        say!(words, "  {}", Theirs::from(&*group.description));
    }
    say!(
        words,
        "  made by {} on {}",
        Theirs::from(&*group.created_by),
        group.created_at.day()
    );
    if group.members.is_empty() {
        say!(words, "  No member.");
    } else {
        say!(words, "  Members:");
        for member in &group.members {
            say!(words, "    {}", super::administrators::entry_line(member));
        }
    }
    named_by_in_words(words, &group.named_by, "  Named by");
}

/// What names a Group, in words, under `heading`.
fn named_by_in_words(words: &mut String, named_by: &NamedBy, heading: &str) {
    if named_by.is_empty() {
        say!(words, "{heading}: nothing.");
        return;
    }
    say!(words, "{heading}:");
    if named_by.administrators {
        say!(words, "    the administrators' list");
    }
    for grant in &named_by.grants {
        say!(
            words,
            "    a Grant of {} on {}",
            grant.access.word(),
            Theirs::from(grant.resource.as_str())
        );
    }
    for application in &named_by.shared_with {
        say!(
            words,
            "    the sharing of {}",
            Theirs::from(application.as_str())
        );
    }
    for application in &named_by.contributors {
        say!(
            words,
            "    the Contributors of {}",
            Theirs::from(application.as_str())
        );
    }
}

/// What the tool says of a Group the administrators' list names that has no
/// member.
fn empty_on_the_list(words: &mut String, group: &GroupView<'_>) {
    if group.members.is_empty() && group.named_by.administrators {
        say!(
            words,
            "The administrators' list names {} and it has no member now: nobody is a Platform administrator through it. Add one with vibe admin group members add, or on the host with vibe setup administrator.",
            Theirs::from(&*group.name)
        );
    }
}

async fn create(args: &CreateArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let body = GroupIn {
        name: args.name.as_str().to_owned(),
        description: args.description.clone(),
    };
    let made: GroupView<'static> =
        send_signed_in(&kept, Method::POST, &ApiPath::Groups.target(), &body).await?;
    let mut words = String::new();
    say!(
        words,
        "Made the Group of the platform {}, with no member yet: vibe admin group members add {} --user <id> adds one.",
        Theirs::from(&*made.name),
        Theirs::from(&*made.name)
    );
    Ok(Done::of(&made, words)?)
}

async fn show(args: &NameArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer = get_signed_in(&kept, &ApiPath::Group(args.name.as_str()).target()).await?;
    let group: GroupView<'static> = shaped(kept.at(), answer)?;
    let mut words = String::new();
    group_in_words(&mut words, &group);
    Ok(Done::of(&group, words)?)
}

async fn describe(args: &DescribeArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let body = DescribeIn {
        description: args.description.clone(),
    };
    let group: GroupView<'static> = send_signed_in(
        &kept,
        Method::POST,
        &ApiPath::Group(args.name.as_str()).target(),
        &body,
    )
    .await?;
    let mut words = String::new();
    say!(words, "Described:");
    group_in_words(&mut words, &group);
    Ok(Done::of(&group, words)?)
}

async fn members(side: Side, args: &MembersChangeArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let entries: Vec<EntryBody> = args
        .user
        .iter()
        .map(|id| EntryBody::User(id.as_str().to_owned()))
        .chain(
            args.email
                .iter()
                .map(|address| EntryBody::Email(address.as_str().to_owned())),
        )
        .collect();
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
        &ApiPath::GroupMembers(args.name.as_str()).target(),
        Some(Bytes::from(Open::from_typed(&body)?.compact())),
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| not_success(kept.at(), &reply))?;
    let changed: MembersChangedView<'static> = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if changed.added.is_empty() && changed.removed.is_empty() {
        say!(
            words,
            "Nothing changed: the Group was so already for everyone named."
        );
    }
    if !changed.added.is_empty() {
        say!(words, "Added to {}:", Theirs::from(&*changed.group.name));
        for entry in &changed.added {
            say!(words, "  {}", entry_words(entry));
        }
    }
    if !changed.removed.is_empty() {
        say!(
            words,
            "Taken out of {}:",
            Theirs::from(&*changed.group.name)
        );
        for entry in &changed.removed {
            say!(words, "  {}", entry_words(entry));
        }
    }
    say!(
        words,
        "From the next request on, this holds everywhere the Group is named."
    );
    empty_on_the_list(&mut words, &changed.group);
    Ok(Done::of(&changed, words)?)
}

async fn remove(args: &RemoveArgs) -> Result<Done, Ending> {
    if args.yes != 1 {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            "remove needs --yes: it removes the Group, its members and every Grant, sharing, Contributors' entry and administrators' entry that names it, and nothing can undo it"
                .to_owned(),
        ));
    }
    let kept = signed_in()?;
    let answer: RemovedView<'static> = send_signed_in(
        &kept,
        Method::DELETE,
        &ApiPath::Group(args.name.as_str()).target(),
        &(),
    )
    .await?;
    let group = &answer.removed;
    let mut words = String::new();
    say!(
        words,
        "Removed the Group of the platform {}.",
        Theirs::from(&*group.name)
    );
    if group.members.is_empty() {
        say!(words, "  It had no member.");
    } else {
        say!(
            words,
            "  Its members, who hold nothing through it any more:"
        );
        for member in &group.members {
            say!(words, "    {}", entry_words(member));
        }
    }
    named_by_in_words(
        &mut words,
        &group.named_by,
        "  What named it, removed with it",
    );
    Ok(Done::of(&answer, words)?)
}
