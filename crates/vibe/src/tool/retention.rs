//! `vibe retention` and `vibe admin retention set|reset` (blackbox/CONTRACT.md,
//! "Delete an Application, and restore it within the retention period (#51):
//! The retention period setting (#199)"): the installation's period for future
//! deletions, and its change by a Platform administrator.
//!
//! `vibe retention` reads `GET /v1/retention` and prints it as it is with
//! `--json`, or in words the number of days and, when set, who set it and
//! when. `set` and `reset` send `PUT` and `DELETE /v1/retention`; the whole
//! number is read before anything is asked, and a text that is not a whole
//! number is exit code `2`. A value outside 1 to 365 is the API's refusal.

use hyper::{Method, StatusCode};

use super::admin::send_signed_in;
use super::argument::Rejected;
use super::theirs::Theirs;
use super::{Done, Ending, Output, call, get_signed_in, not_success, shaped, signed_in};
use crate::api::RetentionIn;
use crate::api_path::ApiPath;
use crate::retention::{ChangedView, View};

/// `vibe retention`.
#[derive(clap::Args)]
pub struct RetentionArgs {
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin retention`.
#[derive(clap::Args)]
pub struct RetentionAdminArgs {
    #[command(subcommand)]
    pub command: RetentionAdminCommand,
}

/// What `vibe admin retention` does.
#[derive(clap::Subcommand)]
pub enum RetentionAdminCommand {
    /// Set the retention period, in whole days from 1 to 365, for future
    /// deletions.
    Set(RetentionSetArgs),
    /// Put the retention period back to its default, 30 days, for future
    /// deletions.
    Reset(RetentionResetArgs),
}

impl RetentionAdminArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            RetentionAdminCommand::Set(args) => args.output.run(set(&args)),
            RetentionAdminCommand::Reset(args) => args.output.run(reset(&args)),
        }
    }
}

/// `vibe admin retention set <days>`.
#[derive(clap::Args)]
pub struct RetentionSetArgs {
    /// The whole number of days, from 1 to 365.
    #[arg(value_parser = whole_days)]
    pub days: u64,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe admin retention reset`.
#[derive(clap::Args)]
pub struct RetentionResetArgs {
    #[command(flatten)]
    pub output: Output,
}

/// Days as digits only: a fraction, a sign, an exponent or text is refused
/// on the command line. A number past what a `u64` holds is still a whole
/// number and outside 1 to 365, so it is sent as the largest one and
/// refused by the API.
fn whole_days(text: &str) -> Result<u64, Rejected> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Rejected::Fixed("days is a whole number from 1 to 365"));
    }
    Ok(text.parse::<u64>().unwrap_or(u64::MAX))
}

/// `vibe retention`: `GET /v1/retention`, by anyone signed in.
pub async fn list(_args: &RetentionArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let view: View = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Retention.target()).await?,
    )?;
    let mut words = String::new();
    match (&view.set_by, view.set_at) {
        (Some(by), Some(at)) => {
            let by = Theirs::from(by.as_str());
            say!(
                words,
                "The retention period is {} days, set by {by} on {}.",
                view.days,
                at.day()
            );
        }
        (None, Some(at)) => say!(
            words,
            "The retention period is {} days, set by unknown on {}.",
            view.days,
            at.day()
        ),
        (_, None) => say!(
            words,
            "The retention period is {} days (the default).",
            view.days
        ),
    }
    Ok(Done::of(&view, words)?)
}

/// `vibe admin retention set <days>`.
pub async fn set(args: &RetentionSetArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let view: ChangedView = send_signed_in(
        &kept,
        Method::PUT,
        &ApiPath::Retention.target(),
        &RetentionIn { days: args.days },
    )
    .await?;
    let mut words = String::new();
    if view.changed {
        say!(
            words,
            "The retention period is now {} days for future deletions.",
            view.retention.days
        );
    } else {
        say!(
            words,
            "The retention period already was {} days: nothing changed.",
            view.retention.days
        );
    }
    Ok(Done::of(&view, words)?)
}

/// `vibe admin retention reset`.
pub async fn reset(_args: &RetentionResetArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let answer = call(
        &kept,
        Method::DELETE,
        &ApiPath::Retention.target(),
        None,
        &[StatusCode::OK],
    )
    .await?
    .map_err(|reply| not_success(kept.at(), &reply))?;
    let view: ChangedView = shaped(kept.at(), answer)?;
    let mut words = String::new();
    if view.changed {
        say!(
            words,
            "The retention period is back at its default of {} days for future deletions.",
            view.retention.days
        );
    } else {
        say!(
            words,
            "The retention period already was the default of {} days: nothing changed.",
            view.retention.days
        );
    }
    Ok(Done::of(&view, words)?)
}
