//! The outbound list's paths of the API (blackbox/CONTRACT.md, "Outbound
//! calls: The list"): the list, in the byte order of `host`, from memory,
//! and its changes by a Platform administrator.

use std::borrow::Cow;
use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;
use serde_json::json;

use super::error::{ApiError, Full};
use super::extract::{Administrator, Signed};
use super::inputs::{Host, RawSegment};
use super::wire::{OutboundAddedView, OutboundHostView, OutboundHostsView, OutboundRemovedView};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::log;
use crate::user::User;

/// `GET /v1/outbound-hosts`, by anyone signed in.
pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    _signed: Signed,
) -> Result<Answer, ApiError> {
    Ok(host.api().outbound_hosts())
}

/// `PUT /v1/outbound-hosts/<entry>`, by a Platform administrator.
pub(super) async fn add<H: ApiHost>(
    State(host): State<Arc<H>>,
    administrator: Administrator,
    RawSegment(Host(entry)): RawSegment<Host>,
) -> Result<Answer, ApiError> {
    host.api().outbound_add(&administrator.user, &entry).await
}

/// `DELETE /v1/outbound-hosts/<entry>`, by a Platform administrator.
pub(super) async fn remove<H: ApiHost>(
    State(host): State<Arc<H>>,
    administrator: Administrator,
    RawSegment(Host(entry)): RawSegment<Host>,
) -> Result<Answer, ApiError> {
    host.api()
        .outbound_remove(&administrator.user, &entry)
        .await
}

impl Api {
    /// The list, in the byte order of `host`, from memory.
    pub(super) fn outbound_hosts(&self) -> Answer {
        let entries = self.outbound.entries();
        let hosts: Vec<OutboundHostView<'_>> = entries
            .iter()
            .map(|kept| OutboundHostView {
                host: Cow::Borrowed(kept.host()),
                added_by: Cow::Borrowed(kept.added_by()),
                added_at: Cow::Borrowed(kept.added_at()),
            })
            .collect();
        Answer::json(StatusCode::OK, &OutboundHostsView { hosts })
    }

    /// Adds `entry`, in the platform database and in memory, within the
    /// bound of an administrators' request.
    async fn outbound_add(
        &self,
        user: &User,
        entry: &crate::outbound::Entry,
    ) -> Result<Answer, ApiError> {
        match crate::outbound::Outbound::add(&self.outbound, entry, &user.id).await {
            Ok(put) => {
                if put.changed {
                    log::record(
                        "outbound-host-added",
                        json!({ "host": put.kept.host(), "by": &user.id }),
                    );
                }
                Ok(Answer::json(
                    StatusCode::OK,
                    &OutboundAddedView {
                        host: Cow::Borrowed(put.kept.host()),
                        added_by: Cow::Borrowed(put.kept.added_by()),
                        added_at: Cow::Borrowed(put.kept.added_at()),
                        changed: put.changed,
                    },
                ))
            }
            Err(crate::outbound::AddProblem::TooMany) => Err(ApiError::TooMany(Full::Hosts)),
            Err(crate::outbound::AddProblem::Database(error)) => Err(error.into()),
        }
    }

    /// Removes `entry`, in the platform database and in memory.
    async fn outbound_remove(
        &self,
        user: &User,
        entry: &crate::outbound::Entry,
    ) -> Result<Answer, ApiError> {
        let removed = crate::outbound::Outbound::remove(&self.outbound, entry).await?;
        if removed.changed {
            log::record(
                "outbound-host-removed",
                json!({ "host": &removed.host, "by": &user.id }),
            );
        }
        Ok(Answer::json(
            StatusCode::OK,
            &OutboundRemovedView {
                host: Cow::Borrowed(&removed.host),
                changed: removed.changed,
            },
        ))
    }
}
