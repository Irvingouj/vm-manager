//! Offline Builder reference. Only the owning commands supply content (ADR 0047).

use std::path::PathBuf;

use serde::Serialize;

use super::{Done, Ending, Exit, Output, Rejected, Theirs, sdk, template};

#[derive(clap::Args)]
pub struct DocsArgs {
    /// Open an exact topic id. Omit it to list the topics.
    topic: Option<String>,
    /// Find literal text in titles, ids, summaries and examples, ignoring ASCII case.
    #[arg(long, value_name = "TEXT", conflicts_with = "topic", value_parser = search)]
    search: Option<String>,
    /// Compare the installed SDK here instead of in the current directory.
    #[arg(long, value_name = "DIRECTORY", default_value = ".")]
    project: PathBuf,
    #[command(flatten)]
    pub output: Output,
}

fn search(text: &str) -> Result<String, Rejected> {
    if text.trim().is_empty() {
        return Err(Rejected::Fixed("give some text to search for"));
    }
    Ok(text.to_ascii_lowercase())
}

pub(super) trait Documented {
    const TOPIC: Topic;
}

#[derive(Serialize)]
pub(super) struct Topic {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<&'static str>,
}

macro_rules! document {
    ($owner:ty, $id:literal, $title:literal, $summary:literal, $body:expr $(,)?) => {
        impl $crate::tool::docs::Documented for $owner {
            const TOPIC: $crate::tool::docs::Topic = $crate::tool::docs::Topic {
                id: $id,
                title: $title,
                summary: $summary,
                body: Some($body),
            };
        }
    };
}
pub(super) use document;

fn catalogue() -> Vec<Topic> {
    let mut topics = vec![
        super::GenerateArgs::TOPIC,
        super::DeployArgs::TOPIC,
        super::DevArgs::TOPIC,
        super::JobsArgs::TOPIC,
        super::OutboundArgs::TOPIC,
        super::PullArgs::TOPIC,
        super::RequestArgs::TOPIC,
    ];
    topics.sort_unstable_by_key(|topic| topic.id);
    topics
}

pub(super) fn starter_index() -> String {
    let mut index = String::new();
    for topic in catalogue() {
        say!(index, "- `vibe docs {}` — {}", topic.id, topic.summary);
    }
    index
}

impl DocsArgs {
    fn topics(&self) -> Result<Vec<Topic>, Ending> {
        let mut topics = catalogue();
        if let Some(id) = &self.topic {
            topics.retain(|topic| topic.id == id);
            if topics.is_empty() {
                return Err(Ending::new(
                    Exit::Failed,
                    "topic-not-found",
                    "Unknown topic. Run vibe docs to list the available topic ids.".to_owned(),
                ));
            }
        } else {
            topics.retain_mut(|topic| {
                let body = topic.body.take().unwrap_or_default();
                self.search.as_ref().is_none_or(|text| {
                    [topic.id, topic.title, topic.summary, body]
                        .iter()
                        .any(|field| field.to_ascii_lowercase().contains(text))
                })
            });
        }
        Ok(topics)
    }
}

#[derive(Serialize)]
struct Page {
    tool_version: &'static str,
    sdk_version: &'static str,
    project_sdk_version: Option<Theirs>,
    warnings: Vec<Theirs>,
    topics: Vec<Topic>,
}

impl Page {
    fn words(&self) -> String {
        let mut text = format!(
            "vibe {} · bundled @vm/sdk {}\n",
            self.tool_version, self.sdk_version
        );
        if let Some(version) = &self.project_sdk_version {
            say!(text, "Installed @vm/sdk: {version}");
        }
        for warning in &self.warnings {
            say!(text, "Warning: {warning}");
        }
        if self.topics.is_empty() {
            say!(
                text,
                "No matching topics. Run vibe docs to list all topics."
            );
        }
        for topic in &self.topics {
            say!(
                text,
                "\nvibe docs {} — {}\n{}",
                topic.id,
                topic.title,
                topic.summary
            );
            if let Some(body) = topic.body {
                say!(text, "\n{}", body.trim_end());
            }
        }
        text
    }
}

pub(super) async fn docs(args: &DocsArgs) -> Result<Done, Ending> {
    let topics = args.topics()?;
    let installed = sdk::project_version(&args.project);
    let warnings = installed.as_deref().and_then(sdk::version_warning);
    let page = Page {
        tool_version: env!("CARGO_PKG_VERSION"),
        sdk_version: template::SDK,
        project_sdk_version: installed.as_deref().map(Theirs::from),
        warnings: warnings.as_deref().map(Theirs::from).into_iter().collect(),
        topics,
    };
    Ok(Done::of(&page, page.words())?)
}
