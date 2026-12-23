//! The installation's Job workers (ADR 0044). Claim no more than we
//! can run. The database enforces the same ceiling across processes.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::api::Unidentified;
use crate::ingress::Installed;
use crate::jobs::{Authority, Claim, Deferral, Dispatch, Reason, ResultOfRun};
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

pub(crate) fn start(installed: Arc<Installed>) -> OwnedTask {
    let database = Arc::clone(installed.api().database());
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
            let installed = Arc::clone(&installed);
            let database = Arc::clone(&database);
            workers.spawn(async move {
                run(installed, database, claim).await;
            });
        }
    })
}

async fn run(installed: Arc<Installed>, database: Arc<PlatformDatabase>, claim: Claim) {
    let attempt = dispatch(&installed, &database, &claim);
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

async fn current<'a>(installed: &Installed, claim: &'a Claim) -> Result<Dispatch<'a>, ResultOfRun> {
    let ended = ResultOfRun::Blocked(Reason::Authority);
    let connected = installed.ingress().oidc().filter(|o| o.uses_oidc());
    let user = match claim.authority {
        Authority::StandIn
            if installed.ingress().sign_in().is_stand_in() && connected.is_none() =>
        {
            // Stand-in only: this attempt owns the User, the lease retains
            // the original identity against which the attempt is checked.
            User::new(claim.user.clone(), ProviderGroup::all(claim.groups.clone()))
        }
        Authority::StandIn => return Err(ended),
        Authority::Tool(digest) => match installed.api().tool_user(digest).await {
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
    claim.for_user(user).ok_or(ended)
}

async fn dispatch(
    installed: &Installed,
    database: &PlatformDatabase,
    claim: &Claim,
) -> ResultOfRun {
    match current(installed, claim).await {
        Ok(job) => crate::hosts::job(installed.ingress(), database, job).await,
        Err(result) => result,
    }
}
