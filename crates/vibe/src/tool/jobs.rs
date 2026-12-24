//! Work owned by the signed-in person. The tool sends no identity fields.

use super::admin::{any_application_name, send_signed_in};
use super::{Done, Ending, Kept, Theirs, get_signed_in, shaped, signed_in};
use crate::api_path::ApiPath;
use crate::jobs::{Action, Change, Every, Job, List, Submit};
use crate::registry::ApplicationName;
use crate::resource_name::JobName;
use hyper::Method;

#[derive(clap::Args)]
pub struct JobsArgs {
    #[command(subcommand)]
    command: JobsCommand,
    /// Print exactly one JSON object on standard output.
    #[arg(long, global = true)]
    pub json: bool,
}

crate::tool::docs::document!(
    JobsArgs,
    "jobs",
    "Background and scheduled Jobs",
    "Queue work as the signed-in User and handle retries.",
    include_str!("jobs.md"),
);

#[derive(clap::Subcommand)]
enum JobsCommand {
    /// Queue one occurrence now.
    Run(New),
    /// Queue recurring work, starting after the first interval.
    Schedule {
        #[command(flatten)]
        job: New,
        /// Whole seconds between occurrences (1 to 31536000).
        #[arg(long, value_name = "SECONDS", value_parser = Every::parse)]
        every: Every,
    },
    /// List your Jobs, newest first.
    List {
        /// The Application, by name.
        #[arg(value_parser = any_application_name)]
        application: ApplicationName,
    },
    /// Stop future occurrences and retries.
    Pause(Target),
    /// Resume paused or blocked work with this sign-in.
    Resume(Target),
    /// Permanently stop future occurrences and retries.
    Cancel(Target),
}

#[derive(clap::Args)]
struct New {
    /// The Application, by name.
    #[arg(value_parser = any_application_name)]
    application: ApplicationName,
    /// Name declared in the Manifest.
    #[arg(value_parser = |text: &str| JobName::new(text).map_err(super::invalid_identifier))]
    name: JobName,
    /// At most 16 KiB of JSON.
    #[arg(
        long,
        value_name = "JSON",
        default_value = "null",
        allow_hyphen_values = true
    )]
    payload: String,
}

#[derive(clap::Args)]
struct Target {
    /// The Application, by name.
    #[arg(value_parser = any_application_name)]
    application: ApplicationName,
    /// Job id from `vibe jobs list`.
    id: String,
}

impl JobsArgs {
    pub(super) async fn run(self) -> Result<Done, Ending> {
        let kept = signed_in()?;
        let mut words = String::new();
        let job: Job = match self.command {
            JobsCommand::List { application } => {
                let path = ApiPath::Jobs(application.as_str()).target();
                let list: List = shaped(kept.at(), get_signed_in(&kept, &path).await?)?;
                if list.jobs.is_empty() {
                    say!(words, "You have no Jobs for this Application.");
                }
                for job in &list.jobs {
                    describe(&mut words, job);
                }
                return Ok(Done::of(&list, words)?);
            }
            JobsCommand::Run(job) => submit(&kept, job, None).await?,
            JobsCommand::Schedule { job, every } => submit(&kept, job, Some(every)).await?,
            JobsCommand::Pause(target) => change(&kept, &target, Action::Pause).await?,
            JobsCommand::Resume(target) => change(&kept, &target, Action::Resume).await?,
            JobsCommand::Cancel(target) => change(&kept, &target, Action::Cancel).await?,
        };
        describe(&mut words, &job);
        Ok(Done::of(&job, words)?)
    }
}

async fn submit(kept: &Kept, job: New, every_seconds: Option<Every>) -> Result<Job, Ending> {
    let path = ApiPath::Jobs(job.application.as_str()).target();
    let body = Submit {
        name: job.name,
        payload_json: job.payload,
        every_seconds,
    };
    send_signed_in(kept, Method::POST, &path, &body).await
}

async fn change(kept: &Kept, target: &Target, action: Action) -> Result<Job, Ending> {
    let path = ApiPath::Job {
        application: target.application.as_str(),
        id: &target.id,
    }
    .target();
    send_signed_in(kept, Method::POST, &path, &Change { action }).await
}

fn describe(words: &mut String, job: &Job) {
    let id = Theirs::from(job.id.as_str());
    let reason = job.reason.map_or("", |reason| reason.word());
    let next = job.next_at.map_or_else(String::new, |at| at.text());
    say!(
        words,
        "{id}   {}   {}   {reason}   {next}",
        job.name,
        job.state.word()
    );
}
