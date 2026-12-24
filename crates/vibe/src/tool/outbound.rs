//! `vibe outbound` and `vibe admin outbound add|remove` (blackbox/
//! CONTRACT.md, "Outbound calls: The tool"): the hosts Applications may
//! call, as the Platform administrators listed them, changed one entry at a
//! time.
//!
//! `vibe outbound` reads `GET /v1/outbound-hosts` and prints it as it is
//! with `--json`, one line an entry in words. `add` and `remove` send
//! `PUT` and `DELETE /v1/outbound-hosts/<entry>`; the entry is read before
//! anything is asked, and a text that is not one is exit code `2`. An
//! answer that is not the `200` asked for is the protocol's own refusal or
//! failure, as every admin command's.

use hyper::{Method, StatusCode};

use super::argument::Rejected;
use super::theirs::Theirs;
use super::{Done, Ending, Output, call, get_signed_in, not_success, shaped, signed_in};
use crate::api::wire::{OutboundAddedView, OutboundHostsView, OutboundRemovedView};
use crate::api_path::ApiPath;
use crate::open::Open;
use crate::outbound::{Entry, MAX_FILTER_BYTES};

/// `vibe outbound`.
#[derive(clap::Args)]
pub struct OutboundArgs {
    #[command(flatten)]
    pub output: Output,
}

crate::tool::docs::document!(
    OutboundArgs,
    "outbound",
    "Outbound calls and Secrets",
    "Check permitted hosts and use a bound credential.",
    include_str!("outbound.md"),
);

/// `vibe admin outbound`.
#[derive(clap::Args)]
pub struct OutboundAdminArgs {
    #[command(subcommand)]
    pub command: OutboundAdminCommand,
}

/// What `vibe admin outbound` does.
#[derive(clap::Subcommand)]
pub enum OutboundAdminCommand {
    /// Allow Applications to call a host: from the next call on, nothing
    /// deployed again.
    Add(OutboundChangeArgs),
    /// Stop allowing it: from the next call on.
    Remove(OutboundChangeArgs),
}

impl OutboundAdminArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            OutboundAdminCommand::Add(args) => args.output.run(change(Change::Add, &args)),
            OutboundAdminCommand::Remove(args) => args.output.run(change(Change::Remove, &args)),
        }
    }
}

/// `vibe admin outbound add <host>` and `remove <host>`.
#[derive(clap::Args)]
pub struct OutboundChangeArgs {
    /// The entry: a name, a name with a port, a wildcard (`*.example.com`),
    /// or an address (`203.0.113.7`, `[2001:db8::7]`), each with or without
    /// a port.
    #[arg(value_parser = entry)]
    pub host: String,
    #[command(flatten)]
    pub output: Output,
}

/// An entry, read as the API reads it; the text as typed is what is sent,
/// so that the installation answers with its kept form.
fn entry(text: &str) -> Result<String, Rejected> {
    match Entry::parse(text) {
        Ok(_) => Ok(text.to_owned()),
        Err(problem) => Err(Rejected::NotAnEntry { problem }),
    }
}

/// `vibe outbound`: `GET /v1/outbound-hosts`, by anyone signed in.
pub async fn list(_args: &OutboundArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let page: OutboundHostsView<'static> = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::OutboundHosts.target()).await?,
    )?;
    let mut words = String::new();
    if page.hosts.is_empty() {
        say!(
            words,
            "No host may be called: nothing leaves an Application until a Platform administrator allows a host, with `vibe admin outbound add <host>`. `vibe outbound` shows what is allowed now."
        );
    }
    for entry in &page.hosts {
        let host = Theirs::from(&*entry.host);
        let by = Theirs::from(&*entry.added_by);
        let day = entry.added_at.day();
        say!(words, "{host}   added by {by} on {day}");
    }
    Ok(Done::of(&page, words)?)
}

/// Which way a change goes.
#[derive(Clone, Copy)]
pub enum Change {
    Add,
    Remove,
}

impl Change {
    fn method(self) -> Method {
        match self {
            Self::Add => Method::PUT,
            Self::Remove => Method::DELETE,
        }
    }
}

/// `vibe admin outbound add <host>` and `remove <host>`.
pub async fn change(kind: Change, args: &OutboundChangeArgs) -> Result<Done, Ending> {
    let kept = signed_in()?;
    let path = ApiPath::OutboundHost(&args.host).target();
    let answer = call(&kept, kind.method(), &path, None, &[StatusCode::OK])
        .await?
        .map_err(|reply| not_success(kept.at(), &reply))?;
    // An add answers more than a remove does; both say the host as kept and
    // whether the list changed.
    let (written, changed, done) = match kind {
        Change::Add => {
            let view: OutboundAddedView<'static> = shaped(kept.at(), answer)?;
            (
                view.host.to_string(),
                view.changed,
                Open::from_typed(&view)?,
            )
        }
        Change::Remove => {
            let view: OutboundRemovedView<'static> = shaped(kept.at(), answer)?;
            (
                view.host.to_string(),
                view.changed,
                Open::from_typed(&view)?,
            )
        }
    };
    let host = Theirs::from(written.as_str());
    let mut words = String::new();
    match (kind, changed) {
        (Change::Add, true) => {
            say!(
                words,
                "Applications may now call {host}, from the next call on."
            );
            if written.starts_with("*.") {
                say!(
                    words,
                    "Every name beneath it is allowed, on the same port, from the next call on."
                );
            }
        }
        (Change::Add, false) => {
            say!(
                words,
                "Applications might already call {host}, from the next call on: nothing changed."
            );
        }
        (Change::Remove, true) => {
            say!(
                words,
                "Applications may no longer call {host}, from the next call on."
            );
        }
        (Change::Remove, false) => {
            say!(
                words,
                "Applications could not call {host} before: it was not on the list. Nothing changed."
            );
        }
    }
    Ok(Done {
        json: done,
        text: words,
    })
}

/// A host asked for in the Operation log's filter: as the list writes an
/// entry, 1 to [`MAX_FILTER_BYTES`] bytes.
pub fn host_filter(text: &str) -> Result<String, Rejected> {
    match Entry::parse(text) {
        Ok(_) if text.len() <= MAX_FILTER_BYTES => Ok(text.to_owned()),
        Ok(_) => Err(Rejected::HostTooLong {
            most: MAX_FILTER_BYTES,
        }),
        Err(problem) => Err(Rejected::NotAnEntry { problem }),
    }
}

#[cfg(test)]
mod tests {
    use super::{entry, host_filter};

    #[test]
    fn a_host_is_refused_in_the_words_it_had() {
        let words = "the port is not a number from 1 to 65535: an entry is a host — a name such as api.example.com, a name with a port such as api.example.com:8443, a wildcard such as *.example.com, or an address such as 203.0.113.7 or [2001:db8::7], with or without a port";
        assert_eq!(
            entry("a.example.com:x").map_err(|e| e.to_string()),
            Err(words.to_owned())
        );
        assert_eq!(
            host_filter("a.example.com:x").map_err(|e| e.to_string()),
            Err(words.to_owned())
        );
        let long = format!("{}.example.com", "a".repeat(super::MAX_FILTER_BYTES));
        let refused = host_filter(&long).map_err(|e| e.to_string());
        assert!(refused.is_err());
    }
}

#[cfg(test)]
mod view_tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::shaped;
    use crate::api::wire::{OutboundAddedView, OutboundHostsView, OutboundRemovedView};

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    #[test]
    fn the_outbound_answers_are_read_as_the_apis_types() {
        let list: OutboundHostsView<'static> = shaped(
            at(),
            json!({"hosts": [{"host": "a.example.com", "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z"}]}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(list.hosts.len(), 1);
        let added: OutboundAddedView<'static> = shaped(
            at(),
            json!({"host": "a", "added_by": "u0", "added_at": "2026-01-01T00:00:00.000000Z", "changed": true}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(added.changed);
        let removed: OutboundRemovedView<'static> =
            shaped(at(), json!({"host": "a", "changed": false})).unwrap_or_else(|_| unreachable!());
        assert!(!removed.changed);
    }

    #[test]
    fn answers_of_another_shape_are_unexpected() {
        for wire in [json!({}), json!([]), json!(null), json!({"hosts": 1})] {
            for ending in [
                shaped::<OutboundHostsView<'static>>(at(), wire.clone()).err(),
                shaped::<OutboundAddedView<'static>>(at(), wire.clone()).err(),
                shaped::<OutboundRemovedView<'static>>(at(), wire).err(),
            ] {
                let ending = ending.unwrap_or_else(|| unreachable!());
                assert_eq!(
                    (ending.reason.as_str(), ending.code),
                    ("unexpected-answer", 1)
                );
            }
        }
    }
}
