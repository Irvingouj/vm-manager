//! Which Application details may be shown from one observation of membership.

use super::{ApplicationRecord, Entry, GroupsUnknown, Standing};
use crate::administrators::Standing as AdminStanding;
use crate::platform_groups::{Membership, Reach};
use crate::user::User;

impl Standing {
    /// Versions, logs, and Secret metadata are visible to Contributors
    /// and Platform administrators.
    pub(crate) fn may_read(self, administrator: AdminStanding) -> Result<bool, GroupsUnknown> {
        Ok(administrator == AdminStanding::Administrator || self.is_contributor()?)
    }
}

/// A change returns a summary even to someone who just removed themselves.
/// Their new standing determines whether it includes the sharing list.
pub(crate) struct Summary<'a> {
    application: &'a ApplicationRecord,
    contributor: bool,
    administrator: AdminStanding,
}

impl<'a> Summary<'a> {
    pub(crate) fn application(&self) -> &'a ApplicationRecord {
        self.application
    }

    pub(crate) fn contributor(&self) -> bool {
        self.contributor
    }

    pub(crate) fn administrator(&self) -> AdminStanding {
        self.administrator
    }

    pub(crate) fn sharing(&self) -> Option<&'a [Entry]> {
        (self.contributor || self.administrator == AdminStanding::Administrator)
            .then_some(&self.application.shared_with)
    }
}

/// A separate lookup requires access to the Application or an
/// administrator. A page with an open link also needs to know `opens`.
pub(crate) enum Viewing<'a> {
    Visible { summary: Summary<'a>, opens: Reach },
    NotShared,
    GroupsUnknown,
    AdministratorsUnknown,
}

impl ApplicationRecord {
    pub(crate) fn summary(
        &self,
        user: &User,
        membership: &Membership,
        administrator: AdminStanding,
    ) -> Result<Summary<'_>, GroupsUnknown> {
        let contributor = match reach_of(self.contributors.iter(), user, membership) {
            Reach::In => true,
            Reach::Out => false,
            Reach::Unknown => return Err(GroupsUnknown),
        };
        Ok(Summary {
            application: self,
            contributor,
            administrator,
        })
    }

    pub(crate) fn viewing(
        &self,
        user: &User,
        membership: &Membership,
        administrator: AdminStanding,
    ) -> Viewing<'_> {
        let Ok(summary) = self.summary(user, membership, administrator) else {
            return Viewing::GroupsUnknown;
        };
        let opens = if summary.contributor {
            Reach::In
        } else {
            reach_of(self.shared_with.iter(), user, membership)
        };
        match (opens, administrator) {
            (Reach::In, _) | (_, AdminStanding::Administrator) => {
                Viewing::Visible { summary, opens }
            }
            (Reach::Unknown, _) => Viewing::GroupsUnknown,
            (Reach::Out, AdminStanding::NotKnown) => Viewing::AdministratorsUnknown,
            (Reach::Out, AdminStanding::NotAnAdministrator) => Viewing::NotShared,
        }
    }
}

/// Whether one of `entries` names `user`: [`Reach::In`] as soon as one
/// does, else unknown when one hangs on members memory does not know.
fn reach_of<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    user: &User,
    membership: &Membership,
) -> Reach {
    let mut reach = Reach::Out;
    let person = membership.person(user.id.as_str());
    for entry in entries {
        match entry.named.reach(user, person) {
            Reach::In => return Reach::In,
            Reach::Unknown => reach = Reach::Unknown,
            Reach::Out => {}
        }
    }
    reach
}
