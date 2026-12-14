//! `vibe versions <application> [--limit <n>] [--json]` and `vibe go-back <application>
//! [--to <number>] [--json]` (blackbox/CONTRACT.md, "Versions, going back,
//! and logs: The commands").
//!
//! Each is a few requests to the installation ([`client`]), each with its
//! own end: the Application (`GET /v1/applications/<name>`), then its
//! Versions, or the go-back itself (`POST .../go-back` with the serving
//! Version the tool saw as `from`, so that a deploy or a go-back between
//! the two requests is the API's `serving-changed`, not a surprise).
//! Text of the installation's reaches words only through [`Theirs`].

use crate::answer::RefusalReason;
use std::fmt::Write as _;

use bytes::Bytes;
use clap::builder::TypedValueParser;
use hyper::{Method, StatusCode};

use super::credential_file::{Kept, Place};
use super::theirs::Theirs;
use super::wire::{GoBackOutput, VersionOutput, VersionsOutput};
use super::{
    Done, Ending, Exit, Output, call, get_signed_in, not_success, read_kept, shaped, unwritten,
};
use crate::api::wire::{ApplicationView, GoBackBody, GoneBackView, VersionsView};
use crate::api_path::ApiPath;
use crate::api_path::shape::LimitQuery;
use crate::open::Open;
use crate::registry::ApplicationName;
use crate::version_number::{GoBack, NotEarlier, VersionNumber};

/// `vibe versions`.
#[derive(clap::Args)]
pub struct VersionsArgs {
    /// The Application, by name.
    pub application: String,
    /// How many of the newest Versions to print: 1 to 1000.
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub limit: u16,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe go-back`.
#[derive(clap::Args)]
pub struct GoBackArgs {
    /// The Application, by name.
    pub application: String,
    /// The Version to serve instead: an earlier one than the serving
    /// Version. Without it, the one just before.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..).try_map(VersionNumber::new))]
    pub to: Option<VersionNumber>,
    #[command(flatten)]
    pub output: Output,
}

/// The kept sign-in and the Application's name, checked: a name no
/// Application can have is one the installation does not have.
pub(super) fn signed_in_for(name: &str) -> Result<Kept, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    if ApplicationName::check(name).is_err() {
        return Err(Ending::new(
            Exit::Refused,
            RefusalReason::NotFound.word(),
            format!(
                "{} is not the name of an Application: see yours with vibe applications",
                Theirs::from(name)
            ),
        ));
    }
    Ok(kept)
}

async fn application(kept: &Kept, name: &str) -> Result<ApplicationView<'static>, Ending> {
    shaped(
        kept.at(),
        get_signed_in(kept, &ApiPath::Application(name).target()).await?,
    )
}

pub(super) async fn versions(args: &VersionsArgs) -> Result<Done, Ending> {
    let name = args.application.as_str();
    let kept = signed_in_for(name)?;
    let application = application(&kept, name).await?;
    let limit = LimitQuery {
        limit: Some(args.limit),
    };
    let target = ApiPath::Versions(name)
        .with_query(&limit)
        .map_err(unwritten)?;
    let list: VersionsView<'static> = shaped(kept.at(), get_signed_in(&kept, &target).await?)?;
    let serving = application.serving_version;
    // Numbers run from 1 without a gap: those before the first printed are
    // the ones not shown.
    let not_shown = list
        .versions
        .first()
        .map_or(0, |first| first.number.saturating_sub(1));
    let mut text = String::new();
    if list.versions.is_empty() {
        writeln!(
            text,
            "{name} ({}) has no Version yet: vibe deploy sends the first.",
            Theirs::from(&*application.address)
        )
        .ok();
    } else {
        writeln!(
            text,
            "The Versions of {name} ({}), oldest first:",
            Theirs::from(&*application.address)
        )
        .ok();
    }
    for version in &list.versions {
        let mark = if Some(version.number) == serving {
            "  (serving)"
        } else {
            ""
        };
        writeln!(
            text,
            "  Version {}  commit {}  deployed {} by {}{mark}",
            version.number,
            Theirs::from(&*version.git_commit),
            version.created_at.text(),
            Theirs::from(&*version.created_by)
        )
        .ok();
    }
    if not_shown > 0 {
        let (versions, are, them) = if not_shown == 1 {
            ("Version", "is", "it")
        } else {
            ("Versions", "are", "them")
        };
        writeln!(
            text,
            "{not_shown} older {versions} {are} not shown: vibe versions {name} --limit <n> shows {them} too (up to 1000)."
        )
        .ok();
        if let Some(number) = serving.filter(|&n| n <= not_shown) {
            writeln!(text, "Version {number}, one of those, serves.").ok();
        }
    }
    Ok(Done::of(
        &VersionsOutput {
            application: name,
            address: &application.address,
            serving_version: serving,
            latest_version: application.latest_version,
            versions: list
                .versions
                .iter()
                .map(|v| VersionOutput {
                    number: v.number,
                    git_commit: &v.git_commit,
                    deployed_at: v.created_at,
                    deployed_by: &v.created_by,
                    serving: Some(v.number) == serving,
                })
                .collect(),
        },
        text,
    )?)
}

pub(super) async fn go_back(args: &GoBackArgs) -> Result<Done, Ending> {
    let name = args.application.as_str();
    let kept = signed_in_for(name)?;
    let application = application(&kept, name).await?;
    let no_previous = || {
        let why = match application.serving_version {
            Some(_) => "its serving Version, Version 1, is its first",
            None => "it has no Version",
        };
        Ending::new(
            Exit::Refused,
            RefusalReason::NoPreviousVersion.word(),
            format!(
                "{name} cannot go back: {why}, so there is nothing to go back to. Nothing was changed"
            ),
        )
    };
    let from = application
        .serving_version
        .and_then(|n| VersionNumber::new(n).ok())
        .ok_or_else(no_previous)?;
    let back = GoBack::new(from, args.to).map_err(|NotEarlier(to)| {
        // With Version 1 serving, even an explicit target has nowhere to go.
        let Some(previous) = from.previous() else {
            return no_previous();
        };
        let earlier = if previous.get() == 1 {
            "the only earlier Version is 1".to_owned()
        } else {
            format!("the earlier Versions are 1 to {previous}")
        };
        Ending::new(
            Exit::Refused,
            "no-such-version",
            format!(
                "Version {to} is not an earlier Version of {name}: Version {from} serves, and {earlier} (vibe versions {name} lists them). Going back only goes to an earlier Version; to serve a later one again, deploy it again. Nothing was changed"
            ),
        )
    })?;
    let request = GoBackBody::of(back).ok_or_else(no_previous)?;
    let body = Bytes::from(Open::from_typed(&request)?.compact());
    let gone = call(
        &kept,
        Method::POST,
        &ApiPath::GoBack(name).target(),
        Some(body),
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| not_success(kept.at(), &reply))?;
    let gone: GoneBackView<'static> = shaped(kept.at(), gone)?;
    let undone: Vec<Theirs> = gone
        .migrations_not_undone
        .iter()
        .map(|migration| Theirs::from(&**migration))
        .collect();
    let mut text = String::new();
    writeln!(
        text,
        "Version {} of {name} now serves at {}, in place of Version {}.",
        gone.serving_version,
        Theirs::from(&*application.address),
        gone.was
    )
    .ok();
    if undone.is_empty() {
        writeln!(
            text,
            "Migrations are not undone by going back; Version {} has every migration Version {} had, so its own database is as its code expects.",
            gone.serving_version,
            gone.was
        ).ok();
    } else {
        writeln!(
            text,
            "Migrations are not undone by going back: the own database keeps what {} made, and Version {}'s code now runs against it. The next deploy must still carry them in migrations/ (a deployed migration is never removed).",
            super::listed(&undone, ", "),
            gone.serving_version
        ).ok();
    }
    // Disabled: made all the same, and said.
    let warnings = application.disabled.as_ref().map(|_| {
        writeln!(
            text,
            "Warning (application-disabled): {}",
            super::disabled_message(name)
        )
        .ok();
        [super::disabled_warning(name)]
    });
    Ok(Done::of(
        &GoBackOutput {
            application: &gone.application,
            address: &application.address,
            serving_version: gone.serving_version,
            was: gone.was,
            migrations_not_undone: &gone.migrations_not_undone,
            disabled: application.disabled.as_ref(),
            warnings,
        },
        text,
    )?)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::shaped;
    use crate::api::wire::{ApplicationView, GoneBackView, VersionsView};

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    fn version() -> serde_json::Value {
        json!({"application": "shop", "number": 2,
            "declared_access": {"resources": {}}, "git_commit": "abc",
            "bundle_sha256": "ff", "migrations": [], "structures": {},
            "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z"})
    }

    /// The API's Versions are read as the API's type, its stored members
    /// open, and the members the tool prints are the ones it names.
    #[test]
    fn the_list_of_versions_is_read_as_the_apis_type() {
        let list: VersionsView<'static> =
            shaped(at(), json!({"versions": [version()]})).unwrap_or_else(|_| unreachable!());
        let [first] = list.versions.as_slice() else {
            unreachable!()
        };
        assert_eq!(
            (
                first.number,
                &*first.git_commit,
                first.created_at.text(),
                &*first.created_by
            ),
            (2, "abc", "2026-01-01T00:00:00.000000Z".to_owned(), "u0")
        );
    }

    /// What is not that shape is an unexpected answer, exit code 1, as it
    /// was when the tool read its own copy.
    #[test]
    fn answers_of_another_shape_are_unexpected() {
        for wire in [
            json!({"versions": [{"number": 2}]}),
            json!({"versions": "x"}),
            json!([]),
            json!(null),
        ] {
            let ending = shaped::<VersionsView<'static>>(at(), wire)
                .err()
                .unwrap_or_else(|| unreachable!());
            assert_eq!(
                (ending.reason.as_str(), ending.code),
                ("unexpected-answer", 1)
            );
        }
        for wire in [json!({"serving_version": 1}), json!({"was": 2}), json!(3)] {
            assert!(shaped::<GoneBackView<'static>>(at(), wire).is_err());
            assert!(shaped::<ApplicationView<'static>>(at(), json!({"address": "a"})).is_err());
        }
        let gone: GoneBackView<'static> = shaped(
            at(),
            json!({"application": "shop", "serving_version": 1, "was": 2,
                "migrations_not_undone": ["0002_b"]}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!((gone.serving_version, gone.was), (1, 2));
        assert_eq!(gone.migrations_not_undone.len(), 1);
    }

    /// An Application that is disabled, and one that has no Version
    /// serving, as the API's own type writes them, are read back as they
    /// were written.
    #[test]
    fn a_disabled_application_and_one_serving_no_version_are_read_as_written() {
        for (serving, disabled) in [(None, true), (Some(2), false), (None, false)] {
            let written = ApplicationView::sample(serving, disabled);
            let wire = serde_json::to_value(&written).unwrap_or_default();
            let read: ApplicationView<'static> =
                shaped(at(), wire).unwrap_or_else(|_| unreachable!());
            assert_eq!(read, written);
        }
    }
}
