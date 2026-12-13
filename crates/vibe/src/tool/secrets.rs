//! The administrator supplies one Secret on standard input. The tool only
//! writes the metadata returned by the API.

use std::io::{IsTerminal, Read};
use std::time::Duration;

use hyper::{Method, StatusCode};
use zeroize::Zeroizing;

use super::admin::{any_application_name, send_signed_in};
use super::theirs::Theirs;
use super::{Done, Ending, Exit, Output, call, get_signed_in, not_success, shaped, signed_in};
use crate::api::wire::{RemovedSecret, SecretsView, SetSecret};
use crate::api_path::ApiPath;
use crate::credentials::application::{Binding, MAX_BYTES, SecretKind, valid};
use crate::hidden::HiddenText;
use crate::registry::ApplicationName;
use crate::resource_name::SecretName;

#[derive(clap::Args)]
pub struct SecretsArgs {
    /// The Application, by name.
    #[arg(value_parser = any_application_name)]
    application: ApplicationName,
    #[command(flatten)]
    pub output: Output,
}

#[derive(clap::Args)]
pub struct SecretAdminArgs {
    #[command(subcommand)]
    command: SecretAdminCommand,
}

#[derive(clap::Subcommand)]
enum SecretAdminCommand {
    /// Set or replace a Secret. Pipe or redirect one value on standard
    /// input (1 to 4096 visible ASCII characters, no spaces).
    Set {
        #[command(flatten)]
        target: Target,
        /// Exact HTTPS host and optional port. The outbound list still applies.
        #[arg(long)]
        host: String,
        #[arg(long, value_enum)]
        kind: SecretKind,
    },
    /// Remove a Secret. Takes effect on the next call.
    Remove(Target),
}

#[derive(clap::Args)]
struct Target {
    /// The Application, by name.
    #[arg(value_parser = any_application_name)]
    application: ApplicationName,
    /// The name used in the Manifest's secrets list.
    #[arg(value_parser = |text: &str| SecretName::new(text).map_err(super::invalid_identifier))]
    name: SecretName,
    #[command(flatten)]
    output: Output,
}

impl SecretAdminArgs {
    fn target(&self) -> &Target {
        match &self.command {
            SecretAdminCommand::Set { target, .. } | SecretAdminCommand::Remove(target) => target,
        }
    }

    pub(super) fn json(&self) -> bool {
        self.target().output.json
    }

    pub(super) async fn run(&self) -> Result<Done, Ending> {
        let kept = signed_in()?;
        let target = self.target();
        let path = ApiPath::Secret {
            application: target.application.as_str(),
            binding: target.name.as_str(),
        }
        .target();
        let mut words = String::new();
        match &self.command {
            SecretAdminCommand::Set { host, kind, .. } => {
                let value = read_value().await.ok_or_else(|| Ending::new(
                    Exit::Failed, "secret-input",
                    "pipe or redirect one Secret on standard input: 1 to 4096 visible ASCII characters, no spaces".into(),
                ))?;
                let body = SetSecret {
                    host: host.clone(),
                    kind: *kind,
                    value,
                };
                let binding: Binding = send_signed_in(&kept, Method::PUT, &path, &body).await?;
                describe(&mut words, &binding);
                Ok(Done::of(&binding, words)?)
            }
            SecretAdminCommand::Remove(_) => {
                let answer = call(&kept, Method::DELETE, &path, None, &[StatusCode::OK])
                    .await?
                    .map_err(|reply| not_success(kept.at(), &reply))?;
                let view: RemovedSecret = shaped(kept.at(), answer)?;
                if view.changed {
                    say!(words, "Removed Secret {}.", view.name.as_str());
                } else {
                    say!(words, "Secret {} was already absent.", view.name.as_str());
                }
                Ok(Done::of(&view, words)?)
            }
        }
    }
}

/// The extra three bytes distinguish the longest input with CRLF from
/// excess input. A pipe that never closes cannot keep the tool waiting.
async fn read_value() -> Option<HiddenText> {
    let mut reading = tokio::task::JoinSet::new();
    reading.spawn_blocking(|| {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            return None;
        }
        let mut input = Zeroizing::new(Vec::with_capacity(MAX_BYTES + 3));
        stdin
            .lock()
            .take(u64::try_from(MAX_BYTES + 3).ok()?)
            .read_to_end(&mut input)
            .ok()?;
        let bytes = input
            .strip_suffix(b"\r\n")
            .or_else(|| input.strip_suffix(b"\n"))
            .unwrap_or(&input);
        if !valid(bytes) {
            return None;
        }
        Some(HiddenText::new(std::str::from_utf8(bytes).ok()?.to_owned()))
    });
    tokio::time::timeout(Duration::from_secs(30), reading.join_next())
        .await
        .ok()??
        .ok()?
}

fn describe(words: &mut String, binding: &Binding) {
    let host = Theirs::from(binding.host.as_str());
    say!(
        words,
        "{}   {host}   {}",
        binding.name.as_str(),
        binding.kind.word()
    );
}

pub(super) async fn list(args: &SecretsArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let path = ApiPath::Secrets {
        application: args.application.as_str(),
    }
    .target();
    let view: SecretsView = shaped(kept.at(), get_signed_in(&kept, &path).await?)?;
    let mut words = String::new();
    if view.secrets.is_empty() {
        say!(words, "No Secrets are set for this Application.");
    }
    for binding in &view.secrets {
        describe(&mut words, binding);
    }
    Ok(Done::of(&view, words)?)
}
