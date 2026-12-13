//! The write-only credential and the metadata a Contributor can read.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::ApiHost;
use super::error::{ApiError, Contributing, Full, Sealing};
use super::extract::{Administrator, ApiJson, Sends, Signed};
use super::forms::FormProblem;
use super::inputs::{AppName, BindingPath, Named};
use super::wire::{RemovedSecret, SecretsView, SetSecret};
use crate::answer::Answer;
use crate::credentials::application::{Binding, Change, Changed};
use crate::credentials::secret::Secret;
use crate::log;
use crate::outbound::Entry;

impl Sends for SetSecret {
    const FORM: &'static str =
        r#"{ "host": "api.example.com", "kind": "bearer" | "api-key", "value": "..." }"#;
}

log::record_type! {
    SecretSet<'a> = "secret-set", Info { by: &'a str, application: &'a str, name: &'a str }
}
log::record_type! {
    SecretRemoved<'a> = "secret-removed", Info { by: &'a str, application: &'a str, name: &'a str }
}

pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(app)): Named<AppName>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    tokio::time::timeout(super::ADMIN_READ_TIME, async {
        let standing = api
            .standing(&app, &signed.user)
            .await?
            .ok_or(ApiError::NoApplication)?;
        if !api.may_read(standing, &signed.user)? {
            return Err(ApiError::NotAContributor(Contributing::ReadSecrets));
        }
        let secrets = api.secrets.list(&app).await?;
        Ok(Answer::json(StatusCode::OK, &SecretsView { secrets }))
    })
    .await
    .map_err(|_| ApiError::Unavailable(super::error::Unavailable::ReadingTookTooLong))?
}

fn changed(result: Changed) -> Result<bool, ApiError> {
    match result {
        Changed::Done => Ok(true),
        Changed::AlreadyAbsent => Ok(false),
        Changed::MissingApplication => Err(ApiError::NoApplication),
        Changed::NoKey => Err(ApiError::NoSecretKey(Sealing::ApplicationSecret)),
        Changed::Full => Err(ApiError::TooMany(Full::Secrets)),
        Changed::NoRandomness => Err(ApiError::NoRandomness),
    }
}

pub(super) async fn set<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(app)): Named<AppName>,
    Named(BindingPath(name)): Named<BindingPath>,
    body: ApiJson<SetSecret>,
) -> Result<Answer, ApiError> {
    // Even the name of a stray JSON member might be the credential.
    let invalid = || ApiError::Invalid {
        problem: FormProblem::Fixed(
            "give an exact HTTPS host with optional port, a scheme and a value of 1 to 4096 visible ASCII bytes",
        ),
        form: SetSecret::FORM,
    };
    let input = body.read().map_err(|_| invalid())?;
    let entry = Entry::parse(&input.host).map_err(|_| invalid())?;
    if entry.text().starts_with("*.")
        || !crate::credentials::application::valid(input.value.as_str().as_bytes())
    {
        return Err(invalid());
    }
    let binding = Binding {
        name,
        host: entry.text().to_owned(),
        kind: input.kind,
    };
    let change = Change::Set(&binding, Secret::from_hidden(input.value));
    changed(host.api().secrets.change(&app, change).await?)?;
    log::report(&SecretSet {
        by: administrator.user.id.as_str(),
        application: app.as_str(),
        name: binding.name.as_str(),
    });
    Ok(Answer::json(StatusCode::OK, &binding))
}

pub(super) async fn remove<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(app)): Named<AppName>,
    Named(BindingPath(name)): Named<BindingPath>,
) -> Result<Answer, ApiError> {
    let changed = changed(
        host.api()
            .secrets
            .change(&app, Change::Remove(&name))
            .await?,
    )?;
    if changed {
        log::report(&SecretRemoved {
            by: administrator.user.id.as_str(),
            application: app.as_str(),
            name: name.as_str(),
        });
    }
    Ok(Answer::json(
        StatusCode::OK,
        &RemovedSecret { name, changed },
    ))
}
