//! `vibe limits` and `vibe admin limits set|reset` (blackbox/CONTRACT.md,
//! "Limits per request: The tool"): the installation's limits, and their
//! change by a Platform administrator.
//!
//! `vibe limits` reads `GET /v1/limits` and prints it as it is with
//! `--json`, one line a limit in words. `set` and `reset` send `PUT` and
//! `DELETE /v1/limits/<name>`; the name (one of the table's) and the whole
//! number are read before anything is asked, and a text that is neither is
//! exit code `2`. A value outside the range is the API's refusal.

use hyper::{Method, StatusCode};

use super::admin::send_signed_in;
use super::argument::Rejected;
use super::theirs::Theirs;
use super::{Done, Ending, Output, call, get_signed_in, not_success, shaped, signed_in};
use crate::api::LimitIn;
use crate::api_path::ApiPath;
use crate::limits::{ChangedView, LimitName, LimitView, LimitsView};

/// `vibe limits`.
#[derive(clap::Args)]
pub struct LimitsArgs {
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin limits`.
#[derive(clap::Args)]
pub struct LimitsAdminArgs {
    #[command(subcommand)]
    pub command: LimitsAdminCommand,
}

/// What `vibe admin limits` does.
#[derive(clap::Subcommand)]
pub enum LimitsAdminCommand {
    /// Set a limit: from the next request on, in every Application, nothing
    /// deployed again.
    Set(LimitSetArgs),
    /// Put a limit back to its default: from the next request on.
    Reset(LimitResetArgs),
}

impl LimitsAdminArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            LimitsAdminCommand::Set(args) => args.output.run(set(&args)),
            LimitsAdminCommand::Reset(args) => args.output.run(reset(&args)),
        }
    }
}

/// `vibe admin limits set <name> <value>`.
#[derive(clap::Args)]
pub struct LimitSetArgs {
    /// The limit's name, as `vibe limits` lists them.
    #[arg(value_parser = limit_name)]
    pub name: LimitName,
    /// The whole number, in the limit's unit.
    #[arg(value_parser = clap::value_parser!(u64))]
    pub value: u64,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin limits reset <name>`.
#[derive(clap::Args)]
pub struct LimitResetArgs {
    /// The limit's name, as `vibe limits` lists them.
    #[arg(value_parser = limit_name)]
    pub name: LimitName,
    #[command(flatten)]
    pub output: Output,
}

/// A limit's name, one of the table's.
fn limit_name(text: &str) -> Result<LimitName, Rejected> {
    LimitName::of(text).ok_or(Rejected::NotALimit)
}

/// A value with its unit: `60 seconds`.
fn with_unit(view: &LimitView, value: u64) -> String {
    format!("{value} {}", view.unit.word())
}

/// `vibe limits`: `GET /v1/limits`, by anyone signed in.
pub async fn list(_args: &LimitsArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let page: LimitsView = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Limits.target()).await?,
    )?;
    let mut words = String::new();
    for limit in &page.limits {
        let name = limit.name.word();
        let now = with_unit(limit, limit.value);
        match (&limit.set_by, limit.set_at) {
            (Some(by), Some(at)) => {
                let by = Theirs::from(by.as_str());
                say!(
                    words,
                    "{name:<20} {now}   (default {}; set by {by} on {})",
                    limit.default,
                    at.day()
                );
            }
            _ => say!(words, "{name:<20} {now}   (the default)"),
        }
    }
    Ok(Done::of(&page, words)?)
}

/// `vibe admin limits set <name> <value>`.
pub async fn set(args: &LimitSetArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let view: ChangedView = send_signed_in(
        &kept,
        Method::PUT,
        &ApiPath::Limit(args.name.word()).target(),
        &LimitIn { value: args.value },
    )
    .await?;
    let name = view.limit.name.word();
    let now = with_unit(&view.limit, view.limit.value);
    let mut words = String::new();
    if view.changed {
        say!(
            words,
            "{name} is now {now}, from the next request on, in every Application."
        );
    } else {
        say!(
            words,
            "{name} already was {now}: nothing changed. It holds for the next request too."
        );
    }
    Ok(Done::of(&view, words)?)
}

/// `vibe admin limits reset <name>`.
pub async fn reset(args: &LimitResetArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let path = ApiPath::Limit(args.name.word()).target();
    let answer = call(&kept, Method::DELETE, &path, None, &[StatusCode::OK])
        .await?
        .map_err(|reply| not_success(kept.at(), &reply))?;
    let view: ChangedView = shaped(kept.at(), answer)?;
    let name = view.limit.name.word();
    let now = with_unit(&view.limit, view.limit.value);
    let mut words = String::new();
    if view.changed {
        say!(
            words,
            "{name} is back at its default, {now}, from the next request on, in every Application."
        );
    } else {
        say!(
            words,
            "{name} already was its default, {now}: nothing changed."
        );
    }
    Ok(Done::of(&view, words)?)
}
