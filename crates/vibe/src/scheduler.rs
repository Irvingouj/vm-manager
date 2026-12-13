//! The installation's Job workers (ADR 0044). Claim no more than we
//! can run. The database enforces the same ceiling across processes.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Empty;
use hyper::{Request, StatusCode, header};
use tokio::task::JoinSet;

use crate::api::Unidentified;
use crate::ingress::{Dispatch, Ingress};
use crate::jobs::{Authority, Claim, Deferral, Reason, ResultOfRun};
use crate::oidc::sessions::Current;
use crate::platform_db::PlatformDatabase;
use crate::task::OwnedTask;
use crate::user::{ProviderGroup, User};

fn unavailable(_: &crate::platform_db::DbError) {
    static SAID: std::sync::LazyLock<crate::throttle::Throttle> =
        std::sync::LazyLock::new(Default::default);
    if crate::log::Mention::OncePerMinute.claim(&SAID) {
        crate::log::report(&crate::platform_db::PlatformDatabaseFailed {
            error: "cannot update the Job queue; will try again".to_owned(),
        });
    }
}

pub fn start(ingress: Arc<Ingress>, database: Arc<PlatformDatabase>) -> OwnedTask {
    OwnedTask::spawn(async move {
        let mut workers = JoinSet::new();
        loop {
            while workers.try_join_next().is_some() {}
            if workers.len() == 4 {
                workers.join_next().await;
            }
            let queue = Arc::clone(&database);
            let claim = crate::wait::forever(Duration::from_millis(150), async move || {
                Claim::take(&queue)
                    .await
                    .inspect_err(unavailable)
                    .ok()
                    .flatten()
            })
            .await;
            let ingress = Arc::clone(&ingress);
            let database = Arc::clone(&database);
            workers.spawn(async move {
                run(ingress, database, Arc::new(claim)).await;
            });
        }
    })
}

async fn run(ingress: Arc<Ingress>, database: Arc<PlatformDatabase>, claim: Arc<Claim>) {
    let attempt = dispatch(&ingress, &database, &claim);
    tokio::pin!(attempt);
    // Renew while in the provider or in a long-running handler. Losing
    // the lease drops the request; the next worker recovers it.
    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    heartbeat.tick().await;
    loop {
        tokio::select! {
            result = &mut attempt => {
                if let Err(error) = claim.finish(&database, result).await {
                    unavailable(&error);
                }
                return;
            }
            _ = heartbeat.tick() => {
                if !matches!(claim.extend(&database).await.inspect_err(unavailable), Ok(true)) { return; }
            }
        }
    }
}

async fn current(ingress: &Ingress, claim: &Claim) -> Result<User, ResultOfRun> {
    let ended = ResultOfRun::Blocked(Reason::Authority);
    let connected = ingress.oidc.as_ref().filter(|o| o.connected().is_some());
    let user = match claim.authority {
        Authority::StandIn if ingress.sign_in.is_stand_in() && connected.is_none() => {
            // Stand-in only: this attempt owns the User, the lease retains
            // the original identity against which the attempt is checked.
            User::new(claim.user.clone(), ProviderGroup::all(claim.groups.clone()))
        }
        Authority::StandIn => return Err(ended),
        Authority::Tool(digest) => match ingress.api.tool_user(digest).await {
            Ok(user) => user,
            Err(Unidentified::NotSignedIn) => return Err(ended),
            Err(Unidentified::SignInUnreachable) => {
                return Err(ResultOfRun::Later(Deferral::Authorization));
            }
            Err(Unidentified::Database(error)) => {
                unavailable(&error);
                return Err(ResultOfRun::Later(Deferral::Authorization));
            }
        },
        Authority::Session(id) => {
            let Some(oidc) = connected else {
                return Err(ended);
            };
            match oidc
                .job_session(id)
                .await
                .inspect_err(unavailable)
                .map_err(|_| ResultOfRun::Later(Deferral::Authorization))?
            {
                Current::User { user, .. } => user,
                Current::None => return Err(ended),
                Current::Unavailable => {
                    return Err(ResultOfRun::Later(Deferral::Authorization));
                }
            }
        }
    };
    if user.id != claim.user {
        return Err(ended);
    }
    Ok(user)
}

async fn dispatch(
    ingress: &Ingress,
    database: &Arc<PlatformDatabase>,
    claim: &Arc<Claim>,
) -> ResultOfRun {
    let user = match current(ingress, claim).await {
        Ok(user) => user,
        Err(result) => return result,
    };
    let Ok(request) = Request::post("/")
        .header(
            header::HOST,
            format!("{}.{}", claim.application, ingress.domain),
        )
        .extension(Dispatch {
            user,
            claim: Arc::clone(claim),
            database: Arc::clone(database),
        })
        .body(Empty::<Bytes>::new())
    else {
        return ResultOfRun::Blocked(Reason::Access);
    };
    let response = crate::hosts::direct(ingress, request).await;
    if let Some(&result) = response.extensions().get::<ResultOfRun>() {
        return result;
    }
    match response.status() {
        StatusCode::NO_CONTENT => ResultOfRun::Succeeded,
        StatusCode::UNAUTHORIZED => ResultOfRun::Blocked(Reason::Authority),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => ResultOfRun::Blocked(Reason::Access),
        StatusCode::SERVICE_UNAVAILABLE
            if !response.headers().contains_key(header::RETRY_AFTER) =>
        {
            ResultOfRun::Blocked(Reason::Access)
        }
        _ if response
            .extensions()
            .get::<crate::ingress::Attempted>()
            .is_some() =>
        {
            ResultOfRun::Failed
        }
        _ => ResultOfRun::Later(Deferral::Dispatch),
    }
}
