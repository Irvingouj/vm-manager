//! The API's gate can authenticate a tool or the installation's stand-in.
//! Reading a credential for a scheduled attempt returns only a User.

use std::sync::Arc;

use crate::administrators::{self, Administrators, Admission, Standing};
use crate::oidc::{Oidc, sessions::Outcome as Renewed};
use crate::platform_db::DbError;
use crate::sign_in::Stated;
use crate::tool_credentials::{self, Digest, Presented, ToolCredentials};
use crate::user::{ProviderGroup, User};
use hyper::HeaderMap;

/// Why the first step, who is calling, refuses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unidentified {
    /// Nobody is signed in, or what was presented signs nobody in.
    #[error("not signed in")]
    NotSignedIn,
    /// The platform database cannot be reached.
    #[error(transparent)]
    Database(#[from] DbError),
    /// The identity provider cannot be asked for the Groups.
    #[error("the company's sign-in cannot be asked")]
    SignInUnreachable,
}

/// How the request's User was signed in.
#[derive(Clone, Copy, Debug)]
pub enum SignedInWith {
    /// With a tool credential, named by its digest.
    ToolCredential(Digest),
    /// Otherwise (for now: the stand-in).
    Otherwise,
}

pub(crate) enum Caller {
    User(SignedUser),
    Setup(Digest),
}

pub(crate) enum SignedUser {
    Verified(Manager),
    Local(Record),
}

/// Both the verified User and how they signed in remain read-only.
pub(crate) struct Manager(Record);

pub(crate) struct Record {
    pub user: User,
    pub with: SignedInWith,
}

/// The installation's administrator list and configured stand-in Group.
/// An individual command never supplies either the list or a Group.
pub(crate) struct Administration<'a> {
    administrators: &'a Administrators,
    stand_in_group: Option<&'a str>,
}

/// Evidence from the gate's one check, retaining the authenticated caller.
#[derive(Clone)]
pub(crate) struct Approval {
    signed: Arc<SignedUser>,
    administrator: administrators::Approval,
}

impl Approval {
    pub(crate) fn record(&self) -> &Record {
        self.signed.record()
    }

    pub(crate) fn administrator(&self) -> &administrators::Approval {
        &self.administrator
    }
}

pub(crate) enum Role {
    Approved(Approval),
    Local,
    NotAnAdministrator,
    NotKnown,
}

impl<'a> Administration<'a> {
    pub(crate) fn new(administrators: &'a Administrators, stand_in_group: Option<&'a str>) -> Self {
        Self {
            administrators,
            stand_in_group,
        }
    }

    pub(crate) fn standing(&self, user: &User) -> Standing {
        let group = self.stand_in_group.map(ProviderGroup::borrowed);
        self.administrators.standing(user, group.as_ref())
    }

    pub(crate) fn admit(&self, user: &User) -> Admission {
        let group = self.stand_in_group.map(ProviderGroup::borrowed);
        self.administrators.admit(user, group.as_ref())
    }

    pub(crate) fn role(&self, signed: &Arc<SignedUser>) -> Role {
        match self.admit(&signed.record().user) {
            Admission::Approved(administrator) => match &**signed {
                SignedUser::Verified(_) => Role::Approved(Approval {
                    signed: Arc::clone(signed),
                    administrator,
                }),
                SignedUser::Local(_) => Role::Local,
            },
            Admission::NotAnAdministrator => Role::NotAnAdministrator,
            Admission::NotKnown => Role::NotKnown,
        }
    }
}

impl Manager {
    pub(crate) fn record(&self) -> &Record {
        &self.0
    }
}

impl SignedUser {
    pub(crate) fn record(&self) -> &Record {
        match self {
            Self::Verified(login) => login.record(),
            Self::Local(record) => record,
        }
    }
}

impl Caller {
    /// Only used when no Authorization header was sent.
    pub(crate) fn stated(stated: Stated) -> Result<Self, Unidentified> {
        let with = SignedInWith::Otherwise;
        let signed = match stated {
            Stated::StandIn(proof) => SignedUser::Verified(Manager(Record {
                user: proof.into_user(),
                with,
            })),
            Stated::Other(other) => SignedUser::Local(Record {
                user: other.into_user().ok_or(Unidentified::NotSignedIn)?,
                with,
            }),
        };
        Ok(Self::User(signed))
    }
}

pub(crate) async fn identify(
    credentials: &ToolCredentials,
    oidc: Option<&Oidc>,
    headers: &HeaderMap,
    stated: Stated,
) -> Result<Caller, Unidentified> {
    match tool_credentials::presented(headers) {
        Presented::Absent => Caller::stated(stated),
        Presented::Present(None) => Err(Unidentified::NotSignedIn),
        Presented::Setup(digest) => Ok(Caller::Setup(digest)),
        Presented::Present(Some(digest)) => {
            let user = tool_user(credentials, oidc, digest).await?;
            let with = SignedInWith::ToolCredential(digest);
            Ok(Caller::User(SignedUser::Verified(Manager(Record {
                user,
                with,
            }))))
        }
    }
}

pub(crate) async fn tool_user(
    credentials: &ToolCredentials,
    oidc: Option<&Oidc>,
    digest: Digest,
) -> Result<User, Unidentified> {
    let Some(found) = credentials.user_of(digest).await? else {
        return Err(Unidentified::NotSignedIn);
    };
    if !found.due {
        return Ok(found.user);
    }
    let Some(oidc) = oidc else {
        return Err(Unidentified::SignInUnreachable);
    };
    match oidc.renew_tool(*digest.bytes()).await {
        Renewed::User(user) if user.id == found.user.id => Ok(user),
        Renewed::User(_) | Renewed::None => Err(Unidentified::NotSignedIn),
        Renewed::Unavailable => Err(Unidentified::SignInUnreachable),
    }
}

// The scripted API gate exercises the same tool branches as a verified
// credential. Only test builds can issue this login without a sign-in.
#[cfg(test)]
impl Caller {
    pub(crate) fn scripted_tool(digest: Digest) -> Self {
        Self::User(SignedUser::Verified(Manager(Record {
            user: User::new("tool".into(), Vec::new()),
            with: SignedInWith::ToolCredential(digest),
        })))
    }
}
