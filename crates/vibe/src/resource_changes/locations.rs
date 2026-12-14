//! A directory is claimed from the worker's checks through publication
//! or undo. Uncertain writes retain the marker for recovery.

use std::sync::Arc;

use super::recovery::Target;
use super::{Added, CLEAN_WAIT, Commands, Intent, Refused, Registration, row_write};
use crate::log;
use crate::resource_name::ResourceName;
use crate::resources::{self, LocationChanged, NewReach, Resource, ResourceKind, Unsettled};
use crate::storage::directory::{Prepared, Refused as DirectoryRefused, segments_of};
use crate::storage::{Directory, Location, Root};

pub(crate) enum Relocated {
    AlreadyThere(String),
    Changed(String),
    Recovered(String),
}

impl Commands<'_> {
    fn root(&self) -> Result<&Arc<Root>, Refused> {
        self.changes
            .storage
            .root
            .as_ref()
            .ok_or(Refused::Storage(DirectoryRefused::NotConfigured))
    }

    async fn prepare(
        &self,
        root: &Arc<Root>,
        name: &ResourceName,
        directory: &str,
        current: Option<&Directory>,
    ) -> Result<Prepared, Refused> {
        // The file worker observes current registrations under the claim
        // lock. The old path can move inside itself or to its own parent.
        let resources = Arc::clone(&self.changes.resources);
        let old = current.map(Directory::path);
        // The worker can outlive this command.
        let own = old.map(std::path::Path::to_path_buf);
        Ok(root
            .prepare(
                &self.changes.storage.files,
                name,
                directory,
                old,
                move || {
                    let mut taken = resources.storage_taken();
                    if let Some(own) = &own {
                        taken.retain(|entry| entry.path != *own);
                    }
                    taken
                },
            )
            .await?)
    }

    pub(super) async fn register_storage(
        &self,
        registration: Registration,
        directory: &str,
    ) -> Result<Added, Refused> {
        let root = self.root()?;
        let prepared = self
            .prepare(root, &registration.name, directory, None)
            .await?;
        let backend = prepared.backend(&self.changes.storage.files);
        let new = registration.ready(NewReach::Storage {
            location: Location::Directory {
                directory: prepared.path().to_string_lossy().into_owned(),
            },
            backend,
        });
        let writing = self.changes.writing(Target::Registration, prepared);
        match self.insert(new).await {
            Ok(resource) => {
                writing.published();
                Ok(Added {
                    resource,
                    warnings: Vec::new(),
                })
            }
            Err(error @ (Refused::Taken | Refused::Full)) => {
                writing.resolved().await;
                Err(error)
            }
            Err(error) => {
                writing.settle_now().await;
                Err(error)
            }
        }
    }

    pub(crate) async fn relocate(
        &self,
        resource: &Arc<Resource>,
        directory: String,
    ) -> Result<Relocated, Refused> {
        if resource.kind != ResourceKind::Storage {
            return Err(Refused::IsDatabase);
        }
        let root = self.root()?;
        let resources = &self.changes.resources;
        let _turn = self.turn(resource, Intent::Edit).await?;
        let current = resource.storage().ok_or(Refused::Missing)?;
        let name = &resource.name;
        if segments_of(&directory).is_some_and(|asked| {
            segments_of(&current.path().to_string_lossy()).is_some_and(|own| asked == own)
        }) {
            report_pending(resource);
            return Ok(Relocated::AlreadyThere(
                current.path().to_string_lossy().into_owned(),
            ));
        }

        let prepared = self.prepare(root, name, &directory, Some(&current)).await?;
        let new = Location::Directory {
            directory: prepared.path().to_string_lossy().into_owned(),
        };
        // Recovery owns the new path if this request loses the answer.
        let ours =
            resource.expect_location_change_if_none_for(self.actor(), prepared.path().to_owned());
        let backend = prepared.backend(&self.changes.storage.files);
        // Declared before Unsettled so cancellation first marks the row
        // unknown, then offers the claim to the recovery task.
        let writing = self
            .changes
            .writing(Target::Location(Arc::clone(resource)), prepared);
        let mut unsettled = Unsettled::new(resources, resource);
        let written = row_write(
            "the change of the Resource's location",
            resources.change_location(resource.id(), name, current.path(), &new),
        )
        .await;
        match written {
            Ok(change @ (LocationChanged::Changed | LocationChanged::Same)) => {
                // Protect the old marker across the swap. At capacity,
                // leave it where it is rather than clean a reused path.
                let hold = root.hold(&current);
                resource.install_location(backend);
                unsettled.settled();
                writing.published();
                let Location::Directory { directory } = new;
                let result = if change == LocationChanged::Changed {
                    resource.clear_location_change();
                    log::report(&resources::ResourceLocationChanged {
                        resource: name,
                        by: self.actor(),
                    });
                    Relocated::Changed(directory)
                } else {
                    // This request wrote nothing. Only a previously lost
                    // change can still owe a record.
                    if ours {
                        resource.clear_location_change();
                    } else {
                        report_pending(resource);
                    }
                    Relocated::Recovered(directory)
                };
                if let Some(hold) = hold {
                    current.clean(hold, CLEAN_WAIT).await;
                }
                Ok(result)
            }
            Ok(LocationChanged::ChangedMeanwhile) => {
                unsettled.settled();
                if ours {
                    resource.clear_location_change();
                }
                writing.resolved().await;
                Err(Refused::LocationChanged)
            }
            Ok(LocationChanged::NoSuchResource) => {
                resource.clear_location_change();
                resources.forget_removed(resource);
                unsettled.settled();
                writing.resolved().await;
                Err(Refused::Missing)
            }
            Err(error) => {
                // A locked reading installs a committed change or undoes
                // only what this attempt made. An unknown row keeps its marker.
                unsettled.settled();
                resources.write_failed(resource);
                writing.settle_now().await;
                Err(error.into())
            }
        }
    }
}

fn report_pending(resource: &Resource) {
    if let Some(pending) = resource.take_location_change() {
        log::report(&resources::ResourceLocationChanged {
            resource: &resource.name,
            by: &pending.by,
        });
    }
}
