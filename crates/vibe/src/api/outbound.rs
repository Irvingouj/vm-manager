use hyper::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;

use super::Api;
use crate::answer::Answer;
use crate::log;
use crate::user::User;

/// The answer of `GET /v1/outbound-hosts`.
#[derive(Serialize)]
struct OutboundHostsView<'a> {
    hosts: Vec<OutboundHostView<'a>>,
}

/// One entry of `GET /v1/outbound-hosts`.
#[derive(Serialize)]
struct OutboundHostView<'a> {
    host: &'a str,
    added_by: &'a str,
    added_at: &'a str,
}

/// The answer of a `PUT /v1/outbound-hosts/<entry>`.
#[derive(Serialize)]
struct OutboundAddedView<'a> {
    host: &'a str,
    added_by: &'a str,
    added_at: &'a str,
    changed: bool,
}

/// The answer of a `DELETE /v1/outbound-hosts/<entry>`.
#[derive(Serialize)]
struct OutboundRemovedView<'a> {
    host: &'a str,
    changed: bool,
}

impl Api {
    /// `GET /v1/outbound-hosts`, by anyone signed in: the list, in the byte
    /// order of `host`, from memory (blackbox/CONTRACT.md, "Outbound
    /// calls: The list").
    pub(super) fn outbound_hosts(&self, method: &Method) -> Answer {
        if method != Method::GET {
            return Answer::method_not_allowed(method, "GET");
        }
        let entries = self.outbound.entries();
        let hosts: Vec<OutboundHostView<'_>> = entries
            .iter()
            .map(|kept| OutboundHostView {
                host: kept.host(),
                added_by: kept.added_by(),
                added_at: kept.added_at(),
            })
            .collect();
        Answer::json(StatusCode::OK, &OutboundHostsView { hosts })
    }

    /// `PUT` and `DELETE /v1/outbound-hosts/<entry>`, by a Platform
    /// administrator (the caller checked before the entry is looked at):
    /// the entry read as the list reads it, then added or removed, in the
    /// platform database and in memory, within the bound of an
    /// administrators' request.
    pub(super) async fn outbound_entry(
        &self,
        user: &User,
        method: &Method,
        written: &str,
    ) -> Answer {
        let add = if *method == Method::PUT {
            true
        } else if *method == Method::DELETE {
            false
        } else {
            return Answer::method_not_allowed(method, "PUT or DELETE");
        };
        let entry = match crate::percent::decode(written, false) {
            Some(text) => crate::outbound::Entry::parse(&text).map_err(|problem| {
                Answer::error(
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    &crate::outbound::problem_words(problem),
                )
            }),
            None => Err(Answer::error(
                StatusCode::BAD_REQUEST,
                "malformed",
                "the entry is not percent-encoded as a path segment: encode it, such as api.example.com%3A8443",
            )),
        };
        let entry = match entry {
            Ok(entry) => entry,
            Err(refused) => return refused,
        };
        if add {
            match crate::outbound::Outbound::add(&self.outbound, &entry, &user.id).await {
                Ok(put) => {
                    if put.changed {
                        log::record(
                            "outbound-host-added",
                            json!({ "host": put.kept.host(), "by": &user.id }),
                        );
                    }
                    Answer::json(
                        StatusCode::OK,
                        &OutboundAddedView {
                            host: put.kept.host(),
                            added_by: put.kept.added_by(),
                            added_at: put.kept.added_at(),
                            changed: put.changed,
                        },
                    )
                }
                Err(crate::outbound::AddProblem::TooMany) => Answer::error(
                    StatusCode::CONFLICT,
                    "too-many",
                    &format!(
                        "the list holds {} hosts already, the most it takes: remove one with `vibe admin outbound remove <host>`, then add this one",
                        crate::outbound::MOST
                    ),
                ),
                Err(crate::outbound::AddProblem::Database(error)) => Answer::unavailable(&error),
            }
        } else {
            match crate::outbound::Outbound::remove(&self.outbound, &entry).await {
                Ok(removed) => {
                    if removed.changed {
                        log::record(
                            "outbound-host-removed",
                            json!({ "host": &removed.host, "by": &user.id }),
                        );
                    }
                    Answer::json(
                        StatusCode::OK,
                        &OutboundRemovedView {
                            host: &removed.host,
                            changed: removed.changed,
                        },
                    )
                }
                Err(error) => Answer::unavailable(&error),
            }
        }
    }
}
