//! `vibe show`, `vibe share`, `vibe unshare` and `vibe contributors add|remove`
//! (blackbox/CONTRACT.md, "Contributors and sharing: The tool"), and the
//! words of an Application's two lists, which `vibe deploy` says too.
//!
//! `vibe show` is `GET /v1/applications/<name>`, printed as it is answered.
//! The four that change something are one request each (`POST
//! .../contributors` or `.../sharing`), whose answer is the Application as
//! it is after, with the entries this request `added` and `removed`.
//!
//! Entries are given on the command line in any order and mix
//! (`--user`, `--email`, `--group`, and `--everyone` for the sharing);
//! they are sent in the order given, which is the order they are added
//! in. Text of the installation's reaches words only through [`Theirs`].

use crate::answer::RefusalReason;
use std::borrow::Cow;
use std::fmt::Write as _;

use bytes::Bytes;
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, FromArgMatches};
use hyper::{Method, StatusCode};

use super::argument::Rejected;
use super::client::Reply;
use super::credential_file::Kept;
use super::theirs::Theirs;
use super::versions::signed_in_for;
use super::wire::{ChangedOutput, VisibleTo};
use super::{Done, Ending, Exit, Output, call, not_success, shaped};
use crate::api::MAX_ENTRY_BYTES;
use crate::api::wire::{
    ApplicationView, ChangeBody, ChangedView, EntryBody, EntryView, IdentifiedApplication,
    ShareKind,
};
use crate::api_path::ApiPath;
use crate::open::Open;
use crate::resources::fits_text;

/// `vibe show`.
#[derive(clap::Args)]
pub struct ShowArgs {
    /// The Application, by name.
    pub application: String,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe contributors`.
#[derive(clap::Args)]
pub struct ContributorsArgs {
    #[command(subcommand)]
    pub command: ContributorsCommand,
}

/// What `vibe contributors` does.
#[derive(clap::Subcommand)]
pub enum ContributorsCommand {
    /// Make people or Groups Contributors of the Application: they can
    /// open it, deploy it, and change both of its lists.
    Add(ChangeArgs<Contributors>),
    /// Take people or Groups off the Application's Contributors (one must
    /// be left).
    Remove(ChangeArgs<Contributors>),
}

impl ContributorsArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            ContributorsCommand::Add(args) => args.dispatch(Change::AddContributors),
            ContributorsCommand::Remove(args) => args.dispatch(Change::RemoveContributors),
        }
    }
}

/// One entry as given on the command line.
enum Given {
    User(String),
    Email(String),
    Group(String),
    PlatformGroup(String),
    Everyone,
}

impl Given {
    /// The entry as the API takes it.
    fn body(&self) -> EntryBody {
        match self {
            // Copied: the entry is written once, into one request's body.
            Self::User(id) => EntryBody::User(id.clone()),
            Self::Email(address) => EntryBody::Email(address.clone()),
            Self::Group(group) => EntryBody::Group(group.clone()),
            Self::PlatformGroup(group) => EntryBody::platform_group(group),
            Self::Everyone => EntryBody::Everyone(true),
        }
    }
}

/// The arguments of the four that change a list: the Application and the
/// entries, in the order given. `L` is the list they change, which says
/// whether `--everyone` is taken (the sharing's, not the Contributors').
pub struct ChangeArgs<L: List> {
    changed: Changed,
    list: std::marker::PhantomData<L>,
}

/// A list the command line changes, as a type: what its entries can name.
pub trait List {
    const ENTRIES: Entries;
}

/// Whom the Application is shared with (`vibe share`, `vibe unshare`).
pub struct SharedWith;

impl List for SharedWith {
    const ENTRIES: Entries = Entries::PeopleAndEveryone;
}

/// The Application's Contributors (`vibe contributors add|remove`).
pub struct Contributors;

impl List for Contributors {
    const ENTRIES: Entries = Entries::People;
}

/// What a change needs of its arguments, whichever list it is for: the
/// part of [`ChangeArgs`] that does not depend on the list the command line
/// is typed by.
struct Changed {
    application: String,
    entries: Vec<Given>,
    output: Output,
}

/// What the entries of a change can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entries {
    /// Users, Groups and emails.
    People,
    /// And everyone.
    PeopleAndEveryone,
}

impl ChangeArgs<SharedWith> {
    pub(super) fn share(self) -> std::process::ExitCode {
        self.dispatch(Change::Share)
    }

    pub(super) fn unshare(self) -> std::process::ExitCode {
        self.dispatch(Change::Unshare)
    }
}

impl<L: List> ChangeArgs<L> {
    /// What the entries can name, from the list the command line is typed
    /// by.
    const ENTRIES: Entries = L::ENTRIES;

    fn dispatch(self, action: Change) -> std::process::ExitCode {
        self.changed.output.run(change(action, &self.changed))
    }
}

/// A user id, Group or email address: 1 to 256 bytes, no control
/// character.
fn entry_text(text: &str) -> Result<String, Rejected> {
    if !fits_text(text, MAX_ENTRY_BYTES) {
        return if text.is_empty() || text.len() > MAX_ENTRY_BYTES {
            Err(Rejected::EntryLength {
                most: MAX_ENTRY_BYTES,
            })
        } else {
            Err(Rejected::Fixed("must hold no control character"))
        };
    }
    Ok(text.to_owned())
}

/// The arguments that name an entry, in the order the command line's help
/// and the group of required arguments list them: each word is the
/// argument's clap id and its long flag.
const ENTRY_FLAGS: [ShareKind; 5] = [
    ShareKind::User,
    ShareKind::Email,
    ShareKind::Group,
    ShareKind::PlatformGroup,
    ShareKind::Everyone,
];

impl<L: List> clap::Args for ChangeArgs<L> {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        let named = |id: &'static str, value: &'static str, help: &'static str| {
            Arg::new(id)
                .long(id)
                .value_name(value)
                .help(help)
                .action(ArgAction::Append)
                .value_parser(entry_text)
        };
        let mut cmd = cmd
            .arg(
                Arg::new("application")
                    .value_name("APPLICATION")
                    .help("The Application, by name")
                    .required(true),
            )
            .arg(named(
                ShareKind::User.word(),
                "ID",
                "A person, by their user id (vibe whoami shows it)",
            ))
            .arg(named(
                ShareKind::Email.word(),
                "ADDRESS",
                "A person, by their email address: the one who signed in here with it",
            ))
            .arg(named(
                ShareKind::Group.word(),
                "GROUP",
                "A Group from the company's directory, by its name",
            ))
            .arg(named(
                ShareKind::PlatformGroup.word(),
                "NAME",
                "A Group of the platform, by its name (vibe groups lists them)",
            ));
        let everyone = Self::ENTRIES == Entries::PeopleAndEveryone;
        if everyone {
            cmd = cmd.arg(
                Arg::new(ShareKind::Everyone.word())
                    .long(ShareKind::Everyone.word())
                    .help("Everyone who can sign in to the installation")
                    .action(ArgAction::SetTrue),
            );
        }
        let entries = ENTRY_FLAGS
            .iter()
            .filter(|flag| everyone || **flag != ShareKind::Everyone)
            .map(|flag| flag.word());
        cmd.arg(
            Arg::new("json")
                .long("json")
                .help("Print exactly one JSON object on standard output")
                .action(ArgAction::SetTrue),
        )
        .group(
            ArgGroup::new("entries")
                .args(entries)
                .multiple(true)
                .required(true),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

impl<L: List> FromArgMatches for ChangeArgs<L> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let application = matches
            .get_one::<String>("application")
            .cloned()
            .ok_or_else(|| clap::Error::new(clap::error::ErrorKind::MissingRequiredArgument))?;
        // Each entry with where it stood on the command line, then put in
        // that order.
        let mut placed: Vec<(usize, Given)> = Vec::new();
        for (flag, make) in [
            (ShareKind::User, Given::User as fn(String) -> Given),
            (ShareKind::Email, Given::Email),
            (ShareKind::Group, Given::Group),
            (ShareKind::PlatformGroup, Given::PlatformGroup),
        ] {
            let id = flag.word();
            if let (Some(indices), Some(values)) =
                (matches.indices_of(id), matches.get_many::<String>(id))
            {
                placed.extend(indices.zip(values.cloned().map(make)));
            }
        }
        if Self::ENTRIES == Entries::PeopleAndEveryone
            && matches.get_flag(ShareKind::Everyone.word())
            && let Some(index) = matches.index_of(ShareKind::Everyone.word())
        {
            placed.push((index, Given::Everyone));
        }
        placed.sort_by_key(|(index, _)| *index);
        Ok(Self {
            changed: Changed {
                application,
                entries: placed.into_iter().map(|(_, given)| given).collect(),
                output: Output {
                    json: matches.get_flag("json"),
                },
            },
            list: std::marker::PhantomData,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

/// Which list a change is of, and which way.
#[derive(Clone, Copy)]
enum Change {
    Share,
    Unshare,
    AddContributors,
    RemoveContributors,
}

impl Change {
    fn path(self, name: &str) -> ApiPath<'_> {
        match self {
            Self::Share | Self::Unshare => ApiPath::Sharing(name),
            Self::AddContributors | Self::RemoveContributors => ApiPath::Contributors(name),
        }
    }

    fn adds(self) -> bool {
        matches!(self, Self::Share | Self::AddContributors)
    }
}

/// The reasons a refusal ends with exit code `3`; any other refusal is a
/// failure (`1`).
const REFUSED: [RefusalReason; 6] = [
    RefusalReason::NotAContributor,
    RefusalReason::NotShared,
    RefusalReason::NotFound,
    RefusalReason::AmbiguousEmail,
    RefusalReason::LastContributor,
    RefusalReason::UnknownGroup,
];

/// The API's refusal, with the exit code the contract gives its reason.
fn refused(kept: &Kept, reply: &Reply) -> Ending {
    let mut ending = not_success(kept.at(), reply);
    let listed = REFUSED.iter().any(|reason| ending.refused_for(*reason));
    if ending.code == Exit::Refused.number() && !listed {
        ending.code = Exit::Failed.number();
    }
    ending
}

/// `GET /v1/applications/<name>`: the Application, or the reply that was
/// not it.
async fn read(
    kept: &Kept,
    name: &str,
) -> Result<Result<IdentifiedApplication<'static>, Reply>, Ending> {
    let answered = call(
        kept,
        Method::GET,
        &ApiPath::Application(name).target(),
        None,
        &[StatusCode::OK],
    )
    .await?;
    match answered {
        Ok(application) => Ok(Ok(shaped(kept.at(), application)?)),
        Err(reply) => Ok(Err(reply)),
    }
}

/// `vibe show`.
pub(super) async fn show(args: &ShowArgs) -> Result<Done, Ending> {
    let name = args.application.as_str();
    let kept = signed_in_for(name)?;
    let application = match read(&kept, name).await? {
        Ok(application) => application,
        Err(reply) => return Err(refused(&kept, &reply)),
    };
    let text = shown(&kept, &application.application);
    Ok(Done::of(&application, text)?)
}

/// The words of `vibe show`.
fn shown(kept: &Kept, application: &ApplicationView<'_>) -> String {
    let mut text = String::new();
    writeln!(
        text,
        "{} ({})",
        Theirs::from(&*application.name),
        kept.at().application_url(&application.address)
    )
    .ok();
    if let Some(description) = application.description.as_deref().filter(|d| !d.is_empty()) {
        writeln!(text, "  {}", Theirs::from(description)).ok();
    }
    match application.serving_version {
        Some(number) => writeln!(text, "  Serving: Version {number}").ok(),
        None => writeln!(text, "  Serving: no Version yet").ok(),
    };
    if let Some(disabled) = &application.disabled {
        writeln!(
            text,
            "  Disabled since {} by {}: its address answers that it is disabled, and none of its code runs. Only a Platform administrator enables it again.",
            disabled.since.text(),
            Theirs::from(&*disabled.by)
        )
        .ok();
    }
    if application.contributor {
        text.push_str("  You are one of its Contributors.\n");
    }
    text.push_str("  Contributors:\n");
    for entry in &application.contributors {
        writeln!(text, "    {}", entry_words(kept, entry)).ok();
    }
    match application.shared_with.as_deref() {
        None => {
            text.push_str(
                "  Whom it is shared with: only its Contributors see that list (and Platform administrators).\n",
            );
        }
        Some([]) => {
            text.push_str("  Shared with nobody: it is visible to its Contributors only.\n");
        }
        Some(shared) => {
            text.push_str("  Shared with:\n");
            for entry in shared {
                writeln!(text, "    {}", entry_words(kept, entry)).ok();
            }
        }
    }
    text
}

/// `vibe share`, `vibe unshare`, `vibe contributors add|remove`.
async fn change(change: Change, args: &Changed) -> Result<Done, Ending> {
    let name = args.application.as_str();
    let kept = signed_in_for(name)?;
    let entries: Vec<EntryBody> = args.entries.iter().map(Given::body).collect();
    let body = if change.adds() {
        ChangeBody {
            add: Some(entries),
            remove: None,
        }
    } else {
        ChangeBody {
            add: None,
            remove: Some(entries),
        }
    };
    let after = call(
        &kept,
        Method::POST,
        &change.path(name).target(),
        Some(Bytes::from(Open::from_typed(&body)?.compact())),
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| refused(&kept, &reply))?;
    let after: ChangedView<'static> = shaped(kept.at(), after)?;
    let ChangedView {
        application,
        application_id: _,
        added,
        removed,
    } = &after;
    let contributors = application.contributors.as_slice();
    // Null to someone who has just taken themselves off the Contributors.
    let shared_with = application.shared_with.as_deref();
    let address = &*application.address;
    let mut text = String::new();
    let what = match change {
        Change::Share => format!("Shared {name} with"),
        Change::Unshare => format!("Unshared {name} from"),
        Change::AddContributors => format!("Added to the Contributors of {name}:"),
        Change::RemoveContributors => format!("Removed from the Contributors of {name}:"),
    };
    let changed = if change.adds() { added } else { removed };
    if changed.is_empty() {
        writeln!(
            text,
            "Nothing changed: {name} was so already for everything asked."
        )
        .ok();
    } else {
        writeln!(text, "{what}").ok();
        for entry in changed {
            writeln!(text, "  {}", entry_words(&kept, entry)).ok();
        }
    }
    text.push_str(&visible_to_words(
        &kept,
        name,
        &kept.at().application_url(address),
        contributors,
        shared_with,
    ));
    Ok(Done::of(
        &ChangedOutput {
            application: name,
            address,
            added,
            removed,
            visible_to: VisibleTo {
                contributors,
                shared_with,
            },
        },
        text,
    )?)
}

/// The caller chooses what to say when neither detail is known.
pub(super) fn person_words(
    id: &Theirs,
    name: Option<Theirs>,
    email: Option<Theirs>,
) -> Option<String> {
    match (name, email) {
        (Some(name), Some(email)) => Some(format!("{name} <{email}> ({id})")),
        (Some(name), None) => Some(format!("{name} ({id})")),
        (None, Some(email)) => Some(format!("<{email}> ({id})")),
        (None, None) => None,
    }
}

/// One entry in words: a person by their name and email when known, and
/// their id; a Group as a Group; everyone as everyone who can sign in to
/// the installation; a pending address as pending until the person's first
/// sign-in with it. With OIDC a person the platform never saw sign in is
/// said so beside their id (a mistyped id shows there); the stand-in keeps
/// no record of people, so nothing is said there.
pub(super) fn entry_words(kept: &Kept, entry: &EntryView<'_>) -> String {
    let entry = &entry.holder;
    let text = |text: Option<&Cow<'_, str>>| text.map(|text| Theirs::from(&**text));
    if let Some(id) = entry.named.user.as_ref().map(|id| Theirs::from(&**id)) {
        let name = text(entry.name.as_ref().and_then(Option::as_ref));
        let email = text(entry.email.as_ref().and_then(Option::as_ref));
        if let Some(person) = person_words(&id, name, email) {
            return person;
        }
        return if kept.through_browser {
            format!("{id} (not seen signing in here yet: check the id)")
        } else {
            id.to_string()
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
    if entry.named.everyone == Some(true) {
        return format!(
            "everyone who can sign in to {}",
            Theirs::from(kept.domain.as_str())
        );
    }
    if entry.named.pending == Some(true)
        && let Some(address) = text(entry.email.as_ref().and_then(Option::as_ref))
    {
        return format!(
            "{address} (pending: nobody has signed in here with it yet; it is the person's from their first sign-in with that address)"
        );
    }
    "an entry this tool does not know".to_owned()
}

/// Who can see the Application now, each by name; or that it is visible
/// to its Contributors only, and that `vibe share` shares it.
pub(super) fn visible_to_words(
    kept: &Kept,
    name: &str,
    address: &Theirs,
    contributors: &[EntryView<'_>],
    shared_with: Option<&[EntryView<'_>]>,
) -> String {
    let named = |entries: &[EntryView<'_>]| {
        entries
            .iter()
            .map(|e| entry_words(kept, e))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut text = String::new();
    let Some(shared_with) = shared_with else {
        writeln!(
            text,
            "Who can see {} ({address}): its Contributors, {}, and whom it is shared with, which only its Contributors see.",
            Theirs::from(name),
            named(contributors),
        )
        .ok();
        return text;
    };
    if shared_with.is_empty() {
        writeln!(
            text,
            "{} ({address}) is visible to its Contributors only: {}. Nobody else can open it until it is shared: `vibe share {} --user <id>` (or --email, --group, --everyone) shares it.",
            Theirs::from(name),
            named(contributors),
            Theirs::from(name),
        )
        .ok();
    } else {
        writeln!(text, "Who can see {} ({address}) now:", Theirs::from(name)).ok();
        writeln!(text, "  Its Contributors: {}", named(contributors)).ok();
        writeln!(text, "  Shared with: {}", named(shared_with)).ok();
    }
    text
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;
    use serde_json::json;

    use super::super::client::{Reply, Route};
    use super::super::credential_file::{Kept, Secret};
    use super::super::theirs::Theirs;
    use super::{REFUSED, entry_text, refused, shaped, shown};
    use crate::answer::RefusalReason;
    use crate::api::wire::{ApplicationView, ChangeBody, ChangedView, EntryBody};

    fn kept() -> Kept {
        Kept {
            domain: "example.test".to_owned(),
            route: Route::Plain(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
            user: Theirs::from("u"),
            groups: Vec::new(),
            credential: Secret::new("a".repeat(43)).unwrap_or_else(|| unreachable!()),
            expires_at: Theirs::from("t"),
            through_browser: false,
        }
    }

    fn answered(status: StatusCode, reason: &str) -> super::Ending {
        let json = Some(json!({"error": {"reason": reason, "message": "m"}}).into());
        refused(&kept(), &Reply { status, json })
    }

    /// The reasons the contract names end with `3`; any other refusal is a
    /// failure (`1`); a platform that could not is `1` too.
    #[test]
    fn the_reasons_it_knows_are_refusals_and_the_others_are_failures() {
        for reason in REFUSED {
            let ending = answered(StatusCode::CONFLICT, reason.word());
            assert_eq!((ending.reason.as_str(), ending.code), (reason.word(), 3));
        }
        assert_eq!(answered(StatusCode::CONFLICT, "something-else").code, 1);
        assert_eq!(
            answered(
                StatusCode::SERVICE_UNAVAILABLE,
                RefusalReason::NotFound.word()
            )
            .code,
            1
        );
        let none = refused(
            &kept(),
            &Reply {
                status: StatusCode::CONFLICT,
                json: None,
            },
        );
        assert_eq!((none.reason.as_str(), none.code), ("unexpected-answer", 1));
    }

    #[test]
    fn an_entry_is_refused_in_the_words_it_had() {
        assert_eq!(
            entry_text("").map_err(|e| e.to_string()),
            Err("must be 1 to 256 bytes".to_owned())
        );
        assert_eq!(
            entry_text(&"a".repeat(257)).map_err(|e| e.to_string()),
            Err("must be 1 to 256 bytes".to_owned())
        );
        assert_eq!(
            entry_text("a\nb").map_err(|e| e.to_string()),
            Err("must hold no control character".to_owned())
        );
    }

    fn application_wire() -> serde_json::Value {
        json!({"name": "shop", "description": "Sells", "address": "shop.example.test",
            "contributors": [{"user": "u1", "name": "Ada", "email": "a@b.test",
                "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}],
            "shared_with": [{"group": "g", "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"},
                {"everyone": true, "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}],
            "contributor": true, "serving_version": 2, "latest_version": 2,
            "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z", "disabled": null})
    }

    /// An Application as the API answers it is read as the API's own type,
    /// and told in these words.
    #[test]
    fn an_application_is_read_as_the_apis_type_and_told() {
        let kept = Kept {
            route: Route::Https {
                port: 443,
                resolve: None,
            },
            ..kept()
        };
        let application: ApplicationView<'static> =
            shaped(kept.at(), application_wire()).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            shown(&kept, &application),
            "shop (https://shop.example.test/)\n  Sells\n  Serving: Version 2\n  You are one of its Contributors.\n  Contributors:\n    Ada <a@b.test> (u1)\n  Shared with:\n    group g (directory)\n    everyone who can sign in to example.test\n"
        );
        let mut disabled = application_wire();
        disabled["disabled"] = json!({"since": "2026-01-01T00:00:00.000000Z", "by": "admin"});
        disabled["shared_with"] = json!(null);
        let application: ApplicationView<'static> =
            shaped(kept.at(), disabled).unwrap_or_else(|_| unreachable!());
        let text = shown(&kept, &application);
        assert!(text.contains(
            "  Disabled since 2026-01-01T00:00:00.000000Z by admin: its address answers"
        ));
        assert!(text.contains("only its Contributors see that list"));
    }

    /// What is not an Application is an unexpected answer, as before: exit
    /// code 1.
    #[test]
    fn an_answer_that_is_not_an_application_is_unexpected() {
        let kept = kept();
        for wire in [json!([1]), json!("x"), json!({"name": "shop"}), json!(null)] {
            let ending = shaped::<ApplicationView<'static>>(kept.at(), wire)
                .err()
                .unwrap_or_else(|| unreachable!());
            assert_eq!(
                (ending.reason.as_str(), ending.code),
                ("unexpected-answer", 1)
            );
        }
        let ending = shaped::<ChangedView<'static>>(kept.at(), application_wire())
            .err()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(ending.reason, "unexpected-answer");
    }

    #[test]
    fn a_change_is_sent_as_the_entries_it_names() {
        let body = ChangeBody {
            add: Some(vec![
                EntryBody::Email("a@b.test".into()),
                EntryBody::Everyone(true),
            ]),
            remove: None,
        };
        assert_eq!(
            serde_json::to_string(&body).unwrap_or_default(),
            r#"{"add":[{"email":"a@b.test"},{"everyone":true}]}"#
        );
    }
}
