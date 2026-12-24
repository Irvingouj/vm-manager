use std::fmt::Write;
use std::process::ExitCode;

use super::theirs::Theirs;
use super::{Done, Ending, Output, get_signed_in, shaped, signed_in, unwritten};
use crate::api::drift::{Entry, Report};
use crate::api_path::{ApiPath, shape::DriftQuery};
use crate::registry::ApplicationName;

#[derive(clap::Args)]
pub struct ApplicationArgs {
    /// The Application, by name.
    #[arg(value_parser = super::admin::any_application_name)]
    pub application: ApplicationName,
    #[command(flatten)]
    pub page: Page,
}

#[derive(clap::Args)]
pub struct Page {
    /// Continue after the application:resource pair printed on the previous page.
    #[arg(long)]
    after: Option<String>,
    #[command(flatten)]
    output: Output,
}

impl Page {
    pub(super) fn run(&self, application: Option<&ApplicationName>) -> ExitCode {
        self.output.run(self.read(application))
    }

    async fn read(&self, application: Option<&ApplicationName>) -> Result<Done, Ending> {
        let kept = signed_in()?;
        let target = application
            .map(ApplicationName::as_str)
            .map_or(ApiPath::AdminDrift, ApiPath::Drift)
            .with_query(&DriftQuery {
                after: self.after.as_deref(),
            })
            .map_err(unwritten)?;
        let report: Report = shaped(kept.at(), get_signed_in(&kept, &target).await?)?;
        let mut text = String::new();
        if report.entries.is_empty() {
            text.push_str("No shared database drift to report on this page.\n");
        }
        for entry in &report.entries {
            describe(&mut text, entry);
        }
        if let Some(next) = &report.next {
            writeln!(
                text,
                "Continue with --after {}",
                Theirs::from(next.as_str())
            )
            .ok();
        }
        Ok(Done::of(&report, text)?)
    }
}

fn describe(text: &mut String, entry: &Entry) {
    writeln!(
        text,
        "{} Version {}, Resource {}: built against {}",
        entry.application, entry.version, entry.resource, entry.built
    )
    .ok();
    let Some(current) = &entry.current else {
        text.push_str("  Details unavailable without a current Grant.\n");
        return;
    };
    writeln!(text, "  Latest pull: {current}").ok();
    let Some(changes) = &entry.changes else {
        text.push_str("  No saved baseline. Breaking changes unknown.\n");
        return;
    };
    if entry.breaking == Some(true) {
        text.push_str("  Includes breaking changes.\n");
    }
    for item in changes {
        write!(
            text,
            "  {}.{}",
            Theirs::from(item.schema.as_str()),
            Theirs::from(item.table.as_str())
        )
        .ok();
        if let Some(column) = &item.column {
            write!(text, ".{}", Theirs::from(column.as_str())).ok();
        }
        let severity = if item.breaking { " (breaking)" } else { "" };
        writeln!(text, ": {}{severity}", item.change.word()).ok();
    }
    if let Some(more) = entry.more.filter(|n| *n > 0) {
        writeln!(text, "  {more} more changes omitted.").ok();
    }
}
