//! `vibe deploy [--project <directory>] [--allow-data-loss] [--timeout
//! <seconds>] [--json]` (blackbox/CONTRACT.md, "Deploying").
//!
//! Made of what the other commands have: `vibe check`'s sign-in, packages and
//! five checks ([`check`]), `vibe pull` ([`Pull`]), `vibe generate`'s data loss
//! ([`data_loss`]) and journal ([`drizzle`]), the own folder, the time and
//! the signals ([`project_tools`]), and `git` run as the project's tools are
//! ([`Cx::git`]).
//!
//! **Order** (the contract's; each step ends the command when it does not
//! hold): the command line, the project, the sign-in (the kept credential
//! and `GET /v1/resources`); git (on the `PATH`, the project in a
//! repository with a commit, nothing of the project's folder
//! uncommitted); `node` and the packages; the Manifest (the SDK's
//! tooling) and the Application of its name (`not-a-contributor`), with
//! its latest Version's migrations; each
//! declared Resource that is registered and pulled, pulled again (a
//! changed structure written into `resources/<name>/`, the only files the
//! deploy writes in the project); the five checks (the last of which builds the bundle it sends); data loss (only when the
//! Application has a Version); the latest Version's migrations against the
//! project's (`migrations-diverged`); the bundle. The latest Version, not
//! the serving one: after going back they differ, and the latest's
//! migrations are the ones applied (blackbox/CONTRACT.md, "Deploying after
//! going back"). Only then is anything
//! sent: the Application created when there is none, and the Version.
//!
//! **Endings.** Everything up to the bundle is held to `--timeout` (300 s
//! without it, `deploy-timed-out`) and ended by `SIGINT`, `SIGTERM` and
//! `SIGHUP` (`interrupted`), as for `vibe check`: the future is dropped,
//! which stops every tool's process group, and the own folder is removed
//! after. Sending has its own ends: [`client::ANSWER_TIMEOUT`] to create
//! the Application, [`SEND_TIMEOUT`] for the Version's answer (migrations
//! run before it); past it, or interrupted while sending, the message says
//! the Version may or may not have gone live.
//!
//! **Bounds.** What is sent is at most [`MAX_VERSION_BYTES`] (the API's
//! limit): the bundle is kept to that much of the tooling's output, the
//! migrations are read to that much in all, and the body is measured
//! before anything is sent; past any of these the deploy ends `too-large`,
//! sending nothing. Of `git status`, each record is kept to
//! [`GIT_RECORD_BYTES`], the first [`MAX_FILES`] paths by path order, the
//! rest counted. Of the tooling's build errors, the first
//! [`MAX_BUILD_ERRORS`]. The rest as [`check`] and [`project_tools`] bound
//! them. A definition's second line is read in its first
//! [`DEFINITION_HEAD_BYTES`].
//!
//! **Blocking work**, as for `vibe check`: reading the project's files,
//! writing a changed definition, parsing the added migrations; bounded as
//! above, on the tool's one thread.
//!
//! Text of the installation's and of the project's reaches words only
//! through [`Theirs`].

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::answer::RefusalReason;
use crate::api::wire::{
    ApplicationView, CreateApplicationBody, DisabledView, Extras, MigrationBody, MigrationFailed,
    MigrationRefused, Recorded, Refusal, StaticAskedIn, StaticBody, StaticFileBody,
    StaticMissingView, VersionBody, VersionView,
};
use crate::api_path::ApiPath;
use crate::open::{Open, lenient};

use super::check::{self, Found, Manifest, Registry};
use super::child::{Kept as KeptOutput, Lines, Sink};
use super::client::{self, Failure, Sign};
use super::credential_file::{Kept, Place};
use super::data_loss::{self, Destroyed, Rows};
use super::drizzle::{self, Journal};
use super::project_tools::{
    Bounded, Cx, DEFAULT_TIMEOUT, Scratch, Signals, TEXT_BYTES, Who, ended, node_is_there,
    own_folder_failed, tool_failed,
};
use super::pull::{By, FileState, Pull};
use super::sharing::{entry_words, visible_to_words};
use super::theirs::Theirs;
use super::wire::{
    BuildFailed, DataLossMigrations, MigrationLoss, NoteReason, Notice, UncommittedChanges,
    VisibleTo, error_done,
};
use super::{
    Done, Ending, Exit, Output, call, get_signed_in, not_success, project_of, read_kept, refusal,
    resource_folder, shaped, sign_in_expired,
};
use crate::migration_text;
use crate::registry::ApplicationName;
use crate::resources::{ResourceKind, ResourceName};
use crate::structure::{Fingerprint, fingerprint_in};

/// `vibe deploy`.
#[derive(clap::Args)]
pub struct DeployArgs {
    /// The project to deploy; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Deploy although a migration this Version adds destroys data while the
    /// Application already has a Version. Only when the Builder has clearly
    /// said that this data may be lost.
    #[arg(long)]
    pub allow_data_loss: bool,
    /// The longest the deploy may take on this machine, in seconds (1 to
    /// 3600; 300 without it). Sending the Version has its own end.
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

/// How the deploy's messages name it.
const WHO: Who = Who {
    command: "vibe deploy",
    the: "the deploy",
    folder: "vibe-deploy",
};

/// The longest the installation may take to answer a Version, once
/// connected: its migrations run before it answers.
const SEND_TIMEOUT: Duration = Duration::from_secs(120);

/// The most a Version may take: the API's limit on a body.
const MAX_VERSION_BYTES: usize = crate::api::MAX_BODY_BYTES;

/// The uncommitted files named one by one; the rest are counted.
const MAX_FILES: usize = 50;

/// What is kept of one record of `git status -z`.
const GIT_RECORD_BYTES: usize = 16 * 1024;

/// The build errors of the SDK's tooling given; the rest are dropped.
const MAX_BUILD_ERRORS: usize = 50;

/// What is read of a definition for its second line.
const DEFINITION_HEAD_BYTES: u64 = 4 * 1024;

/// Where the deploy is, for the message of one that ran out of time or was
/// interrupted.
#[derive(Clone, Copy)]
enum Stage {
    Check(check::Stage),
    Git,
    Application,
    Pulling,
    ReadingMigrations,
}

impl Stage {
    fn words(self) -> &'static str {
        match self {
            Self::Check(stage) => stage.words(),
            Self::Git => "asking git whether everything is committed",
            Self::Application => "asking the installation for the Application",
            Self::Pulling => "pulling the declared Resources' structures again",
            Self::ReadingMigrations => "reading the migrations of migrations/",
        }
    }
}

pub(super) async fn deploy(args: &DeployArgs) -> Result<Done, Ending> {
    let project = project_of(args.project.as_deref(), "vibe deploy")?;
    // Node resolves packages from the real path, and the tools are given
    // absolute paths.
    let project = std::fs::canonicalize(&project).map_err(|error| {
        Ending::new(
            Exit::Failed,
            "project-file",
            format!(
                "the project's folder cannot be read ({error}): make it readable by you, then run vibe deploy again"
            ),
        )
    })?;
    // In place before the first tool starts, and kept until the command
    // ends: a signal ends the work on the machine, and the sending.
    let mut signals = Signals::listen(&WHO)?;
    let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let stage = Cell::new(Stage::Check(check::Stage::SignIn));
    let prepared = match signals
        .within(limit, prepared(&project, &own.path, args, &stage))
        .await
    {
        Bounded::Ended(prepared) => prepared,
        Bounded::TimedOut => Err(Ending::new(
            Exit::Failed,
            "deploy-timed-out",
            format!(
                "vibe deploy did not end within {} s and was stopped, with everything it started; it was in {}, and nothing was sent to the installation. Look at what that runs (src/db/schema.ts and what it imports are run by drizzle-kit), or give more time with --timeout <seconds>, then run vibe deploy again",
                limit.as_secs(),
                stage.get().words()
            ),
        )),
        Bounded::Interrupted(signal) => Err(Ending::new(
            Exit::Failed,
            "interrupted",
            format!(
                "vibe deploy was interrupted ({signal}) in {}, and stopped everything it had started; nothing was sent to the installation: run vibe deploy again",
                stage.get().words()
            ),
        )),
    };
    // The own folder is kept until the sending ends: it holds the bundle's
    // source map, which places an installation's refusal of the load in the
    // project.
    let ready = prepared?;
    // Its own ends are the requests'; this one is above them, so that only
    // a signal ends the sending here.
    let sending = SEND_TIMEOUT
        .saturating_add(client::ANSWER_TIMEOUT)
        .saturating_add(client::CONNECT_TIMEOUT.saturating_mul(2))
        .saturating_add(Duration::from_secs(5))
        // Each static file is sent in a time of its own, and which are
        // lacking is asked once.
        .saturating_add(client::ANSWER_TIMEOUT)
        .saturating_add(
            SEND_TIMEOUT.saturating_mul(ready.statics.as_ref().map_or(0, |statics| {
                u32::try_from(statics.files.len()).unwrap_or(u32::MAX)
            })),
        );
    // Whether this deploy created the Application and it has no Version
    // that the tool knows of: set by `send`.
    let created = Cell::new(Origin::Existing);
    let sent = match signals.within(sending, send(&ready, &created)).await {
        Bounded::Ended(sent) => sent,
        Bounded::TimedOut => Err(maybe_live(
            Unsure::Unreachable,
            &format!("it did not answer within {} s", sending.as_secs()),
        )),
        Bounded::Interrupted(signal) => Err(maybe_live(
            Unsure::Interrupted,
            &format!("vibe deploy was interrupted ({signal}) while sending the Version"),
        )),
    };
    drop(own);
    sent.map_err(|ending| {
        if created.get() == Origin::Created {
            created_stays(ending, &ready.name)
        } else {
            ending
        }
    })
}

words! {
    /// The endings of a deploy that cannot say whether the Version went live.
    Unsure {
        Unreachable => "unreachable",
        Interrupted => "interrupted",
    }
}

/// An ending after this deploy created the Application and before a
/// Version of it was taken: the Application stays, and the error says so
/// (`"created": true` beside its reason, and a sentence after its message).
fn created_stays(ending: Ending, name: &str) -> Ending {
    let unsure = Unsure::of(&ending.reason).is_some();
    let sentence = if unsure {
        format!(
            "This deploy created the Application {name}, which stays: unless the Version went live, {name} now exists with no Version (nothing is at its address), and the next vibe deploy will send its first Version."
        )
    } else {
        format!(
            "This deploy created the Application {name}, which stays: it now exists with no Version (nothing is at its address), and the next vibe deploy will send its first Version."
        )
    };
    ending.amended(&sentence, "created", &true)
}

/// An ending while the Version was being sent: it may or may not have gone
/// live.
fn maybe_live(reason: Unsure, why: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        reason.word(),
        format!(
            "no answer the tool understands came back for the Version ({why}): it may or may not have gone live. Look with vibe applications (the Application's serving Version) before deploying again"
        ),
    )
}

/// The Application of the Manifest's name, when the installation has one.
struct Existing {
    application: ApplicationView<'static>,
    /// The latest Version's migrations, when the Application has a
    /// Version: the ones applied to its own database.
    latest: Option<Vec<Recorded>>,
}

/// One migration of `migrations/`, in the journal's order.
pub(super) struct ProjectMigration {
    pub name: String,
    pub sql: String,
}

/// Everything needed to send the Version, made on the machine.
struct Ready {
    kept: Kept,
    name: ApplicationName,
    description: Option<String>,
    existing: Option<Existing>,
    /// The request's body, at most [`MAX_VERSION_BYTES`].
    body: Bytes,
    git_commit: String,
    added: Vec<String>,
    structures: BTreeMap<String, Fingerprint>,
    pulled: Vec<PulledResource>,
    warnings: Vec<Notice>,
    notes: Vec<Notice>,
    /// Where the bundle's places are mapped to the project's: the project,
    /// the command's own folder, the SDK's tooling and the source map.
    project: PathBuf,
    own: PathBuf,
    tooling: PathBuf,
    /// None when the project's SDK makes no source map.
    map: Option<PathBuf>,
    /// The static files the Version lists, when the Manifest has `static`.
    statics: Option<Statics>,
}

/// The static files of a deploy, read from the folder and hashed.
pub(super) struct Statics {
    not_found: crate::static_site::NotFound,
    files: Vec<Carried>,
}

/// A static file of a deploy: where it is, and its digest and size.
struct Carried {
    path: String,
    on_disk: PathBuf,
    digest: crate::static_site::Digest,
    size: u64,
}

/// What `vibe deploy --json` says of the static files: `static`, only when
/// the Manifest has it.
#[derive(Serialize)]
struct StaticOutput {
    files: usize,
    sent: usize,
    bytes_sent: u64,
}

/// A Resource of a deploy's pull and the files it changed.
#[derive(Debug, Serialize)]
struct PulledResource {
    changed: bool,
    files: Vec<String>,
    resource: String,
}

/// How a declared Resource was pulled again.
enum Again {
    /// Pulled: its fingerprint (none for a Storage Resource, which has no
    /// structure), and the files written.
    Pulled {
        fingerprint: Option<Fingerprint>,
        files: Vec<String>,
    },
    /// Not pulled: the User holds no Grant on it.
    NoGrant,
    /// Not pulled: its shared database did not answer.
    Unavailable,
    /// A Storage Resource not pulled again: its `storage.json` is used as
    /// it is, with a warning of its own.
    StorageNotPulled { why: NotPulled },
    /// Not registered or not pulled: left to the checks.
    Left,
}

/// Whether the Application is one this deploy made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// It was there before.
    Existing,
    /// This deploy created it.
    Created,
}

/// Why a Resource could not be pulled again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotPulled {
    /// The User holds no Grant on it.
    NoGrant,
    /// Its shared database did not answer.
    Unavailable,
}

/// Whether a definition's fingerprint could be read from the project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Definition {
    /// It could.
    Read,
    /// It could not.
    Unread,
}

/// Every step on the machine, in order; what to send.
async fn prepared(
    project: &Path,
    own: &Path,
    args: &DeployArgs,
    stage: &Cell<Stage>,
) -> Result<Ready, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    let registry = check::registry(&kept).await?;
    let cx = Cx::new(project, own, &WHO);

    stage.set(Stage::Git);
    let git_commit = committed(&cx).await?;

    stage.set(Stage::Check(check::Stage::Node));
    node_is_there(&cx, &WHO).await?;
    stage.set(Stage::Check(check::Stage::Packages));
    let packages = check::packages(project, &WHO)?;

    let mut found = Found::default();
    stage.set(Stage::Check(check::Stage::Manifest));
    let manifest = check::manifest(&cx, &packages, &mut found, &WHO).await?;
    let existing = match &manifest {
        Some(manifest) => {
            stage.set(Stage::Application);
            application(&kept, manifest).await?
        }
        None => None,
    };

    stage.set(Stage::Pulling);
    let mut again = BTreeMap::new();
    if let Some(manifest) = &manifest {
        for name in manifest.declared.keys() {
            again.insert(
                name.as_str(),
                pull_again(project, name, &kept, &registry).await?,
            );
        }
    }

    if let Some(manifest) = &manifest {
        stage.set(Stage::Check(check::Stage::Resources));
        check::resources(
            project,
            &manifest.declared,
            &manifest.kinds,
            &registry,
            &mut found,
        );
    }
    stage.set(Stage::Check(check::Stage::Migrations));
    check::migrations(&cx, &packages, &mut found, &WHO).await?;
    stage.set(Stage::Check(check::Stage::Types));
    check::types(&cx, &packages, &mut found, &WHO).await?;
    // The `load` check builds the bundle this deploy sends: once.
    let built = match &manifest {
        Some(manifest) if !check::manifest_has_problems(&found) => {
            stage.set(Stage::Check(check::Stage::Load));
            super::load::check(&cx, &packages, manifest, &mut found, &WHO).await?
        }
        _ => None,
    };
    // The sixth check, `static`, after `load`.
    let folder = match &manifest {
        Some(manifest) if !check::manifest_has_problems(&found) => {
            stage.set(Stage::Check(check::Stage::Static));
            check::statics(project, manifest, &mut found)
        }
        _ => None,
    };

    let mut structures = BTreeMap::new();
    let mut pulled = Vec::new();
    let mut changed: Vec<(String, Vec<String>)> = Vec::new();
    let mut storage_changed: BTreeSet<String> = BTreeSet::new();
    for (name, how) in again {
        let files = match how {
            Again::Pulled { fingerprint, files } => {
                if let Some(fingerprint) = fingerprint {
                    structures.insert(name.to_owned(), fingerprint);
                } else {
                    // A Storage Resource's pull has no structure: it is
                    // never in `structures` (blackbox/CONTRACT.md,
                    // "Pulling a Storage Resource, checking and deploying").
                    storage_changed.insert(name.to_owned());
                }
                files
            }
            Again::NoGrant | Again::Unavailable => {
                let definition = match definition_fingerprint(project, name) {
                    Some(fingerprint) => {
                        structures.insert(name.to_owned(), fingerprint);
                        Definition::Read
                    }
                    None => Definition::Unread,
                };
                let why = if matches!(how, Again::NoGrant) {
                    NotPulled::NoGrant
                } else {
                    NotPulled::Unavailable
                };
                not_pulled(name, why, definition, &mut found);
                Vec::new()
            }
            Again::StorageNotPulled { why } => {
                storage_not_pulled(name, why, &mut found);
                Vec::new()
            }
            Again::Left => Vec::new(),
        };
        pulled.push(PulledResource {
            changed: !files.is_empty(),
            // Copied: the changed files are named again in the notes below.
            files: files.clone(),
            resource: name.to_owned(),
        });
        if !files.is_empty() {
            changed.push((name.to_owned(), files));
        }
    }
    for (name, files) in &changed {
        // A Storage Resource's file holds its name and contact, never a
        // structure.
        let said = if storage_changed.contains(name) {
            format!(
                "{} changed since it was pulled: {} updated to it, and this Version was built against it. Commit {}",
                name,
                files.join(" and "),
                files.join(" and ")
            )
        } else {
            format!(
                "The structure of {name} changed since it was pulled: {} updated to it, and this Version was built against the new structure. Commit {}",
                files.join(" and "),
                files.join(" and ")
            )
        };
        found.notes.push(
            Notice::note(NoteReason::StructureUpdated, said)
                .with("resource", name)
                .with("files", files),
        );
    }
    if !found.problems.is_empty() {
        // The check's own ending, which a problem always makes.
        return Err(
            match check::report(found, &changed_preface(&changed, &storage_changed)) {
                Err(ending) => ending,
                Ok(_) => tool_failed("vibe deploy", "found problems and no ending", &WHO),
            },
        );
    }
    let Some(manifest) = manifest else {
        // A Manifest that cannot be read is a problem of the check's.
        return Err(tool_failed(
            "the SDK's tooling (manifest)",
            "gave no Manifest and no problem with it",
            &WHO,
        ));
    };

    let statics = match (&manifest.static_files, folder) {
        (Some(wanted), Some(folder)) => {
            stage.set(Stage::Check(check::Stage::Static));
            Some(hashed(wanted.not_found, folder)?)
        }
        _ => None,
    };

    stage.set(Stage::ReadingMigrations);
    let migrations = project_migrations(project, &WHO)?;
    let latest = existing.as_ref().and_then(|e| e.latest.as_ref());
    let applied: BTreeSet<&str> = latest
        .map(|list| list.iter().map(|m| m.name.as_str()).collect())
        .unwrap_or_default();
    let added: Vec<&ProjectMigration> = migrations
        .iter()
        .filter(|m| !applied.contains(m.name.as_str()))
        .collect();
    if latest.is_some() && !args.allow_data_loss {
        loses_nothing(project, &migrations, &added)?;
    }
    if let Some(latest) = latest {
        continues(latest, &migrations)?;
    }

    let Some(built) = built else {
        // A project that does not build is a problem of the check's.
        return Err(tool_failed(
            "vibe deploy",
            "built no bundle and found no problem",
            &WHO,
        ));
    };
    let body = body(
        &built.bundle,
        &manifest,
        &git_commit,
        &migrations,
        &structures,
        statics.as_ref(),
        &WHO,
    )?;
    Ok(Ready {
        kept,
        // The names only, once, for what is printed.
        added: added.iter().map(|m| m.name.clone()).collect(),
        // Refused already by `application`, step 4, when it is no name.
        name: manifest_name(&manifest)?,
        description: manifest.description,
        existing,
        body,
        git_commit,
        structures,
        pulled,
        warnings: found.warnings,
        notes: found.notes,
        project: project.to_path_buf(),
        own: own.to_path_buf(),
        tooling: packages.tooling,
        map: built.map,
        statics,
    })
}

/// The files of the folder, each read once to its digest and size as it is
/// now (the installation checks the bytes it is sent against the digest).
fn hashed(
    not_found: crate::static_site::NotFound,
    folder: super::static_folder::Folder,
) -> Result<Statics, Ending> {
    let mut files = Vec::with_capacity(folder.files.len());
    for entry in folder.files {
        let hashed = super::static_folder::hash(&entry.on_disk).map_err(|error| {
            Ending::new(
                Exit::Failed,
                "project-file",
                format!(
                    "the static file {} cannot be read ({error}): make it readable by you, then run vibe deploy again",
                    Theirs::from(entry.path.as_str())
                ),
            )
        })?;
        files.push(Carried {
            path: entry.path,
            on_disk: entry.on_disk,
            digest: hashed.digest,
            size: hashed.size,
        });
    }
    Ok(Statics { not_found, files })
}

/// What the message of a failed deploy says first when a pull changed
/// files: the structures of the databases among them, and the files of the
/// Storage Resources, whose pull has no structure.
fn changed_preface(changed: &[(String, Vec<String>)], storages: &BTreeSet<String>) -> String {
    if changed.is_empty() {
        return String::new();
    }
    let databases: Vec<&str> = changed
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !storages.contains(*name))
        .collect();
    let storage: Vec<&str> = changed
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| storages.contains(*name))
        .collect();
    let files: Vec<&str> = changed
        .iter()
        .flat_map(|(_, files)| files.iter().map(String::as_str))
        .collect();
    let mut said = String::new();
    if !databases.is_empty() {
        said.push_str(&format!(
            "The structure of {} changed since it was pulled, and the project was checked against the new structure; ",
            databases.join(", ")
        ));
    }
    if !storage.is_empty() {
        said.push_str(&format!(
            "{} changed since it was pulled; ",
            storage.join(", ")
        ));
    }
    format!("{said}{} updated to it (commit them); ", files.join(", "))
}

/// The warning for a declared Storage Resource that could not be pulled
/// again: the project's `storage.json` is used as it is. It says nothing of
/// a structure or of `schema.ts`, which the Resource has none of.
fn storage_not_pulled(name: &str, cause: NotPulled, found: &mut Found) {
    let why = if cause == NotPulled::NoGrant {
        "you hold no Grant on it"
    } else {
        "its pull did not answer"
    };
    found.warnings.push(
        Notice::new(
            "storage-not-pulled",
            format!(
                "The Storage Resource {name} could not be pulled again ({why}), so resources/{name}/storage.json was used as it is. Pull it again with `vibe pull {name}` when the installation takes it, and deploy again"
            ),
        )
        .with("resource", name),
    );
}

/// The warning for a declared database Resource that could not be pulled
/// again: added to the check's `own-grant-below-declared` for it when the
/// User holds no Grant, else `structure-not-pulled`.
fn not_pulled(name: &str, cause: NotPulled, definition: Definition, found: &mut Found) {
    let no_grant = cause == NotPulled::NoGrant;
    let why = if no_grant {
        "you hold no Grant on it"
    } else {
        "its shared database did not answer"
    };
    let fingerprint = if definition == Definition::Unread {
        " Its fingerprint could not be read from the definition's second line, so the Version records none for it."
    } else {
        ""
    };
    let said = format!(
        "The structure of {name} could not be pulled again ({why}), so the definition in the project, resources/{name}/schema.ts, was used as it is.{fingerprint}"
    );
    if no_grant
        && let Some(warning) = found
            .warnings
            .iter_mut()
            .find(|w| w.reason == "own-grant-below-declared" && w.says("resource", name))
    {
        warning.message.push_str(". ");
        warning.message.push_str(&said);
        return;
    }
    found.warnings.push(
        Notice::new(
            "structure-not-pulled",
            format!("{said} Pull it again with `vibe pull {name}` when it answers, and deploy again to build against its structure as it is then"),
        )
        .with("resource", name),
    );
}

/// Step 5 for one declared Resource: pulled again when it is registered and
/// pulled; a refusal for want of a Grant, or a shared database that does
/// not answer, leaves the definition as it is. A Storage Resource's pull
/// writes `storage.json`, never a structure; one that is not pulled is left
/// to the checks.
async fn pull_again(
    project: &Path,
    name: &str,
    kept: &Kept,
    registry: &Registry,
) -> Result<Again, Ending> {
    let Some(kind) = registry.kind_of(name) else {
        return Ok(Again::Left);
    };
    let storage = kind == ResourceKind::Storage;
    let Ok(typed) = ResourceName::new(name) else {
        return Ok(Again::Left);
    };
    if registry.access_of(name).is_none()
        || if storage {
            !check::is_storage_pulled(project, name)
        } else {
            !check::is_pulled(project, name)
        }
    {
        return Ok(Again::Left);
    }
    let pull = Pull::prepare(project, &typed, "vibe deploy", By::Deploy)?;
    match pull.fetch(kept).await {
        Ok(pulled) => Ok(Again::Pulled {
            fingerprint: pulled.fingerprint,
            files: pulled
                .files
                .into_iter()
                .filter_map(|file| (file.state == FileState::Written).then_some(file.shown))
                .collect(),
        }),
        // A Storage Resource not pulled again uses the `storage.json` of the
        // project, with a warning of its own: nothing of a structure, which
        // it has none of.
        Err(ending) if storage && ending.refused_for(RefusalReason::NoGrant) => {
            Ok(Again::StorageNotPulled {
                why: NotPulled::NoGrant,
            })
        }
        Err(ending) if storage && ending.refused_for(RefusalReason::StructureUnavailable) => {
            Ok(Again::StorageNotPulled {
                why: NotPulled::Unavailable,
            })
        }
        Err(ending) if ending.refused_for(RefusalReason::NoGrant) => Ok(Again::NoGrant),
        Err(ending) if ending.refused_for(RefusalReason::StructureUnavailable) => {
            Ok(Again::Unavailable)
        }
        Err(ending) => Err(ending),
    }
}

/// The fingerprint the second line of `resources/<name>/schema.ts` gives.
fn definition_fingerprint(project: &Path, name: &str) -> Option<Fingerprint> {
    let mut head = Vec::new();
    File::open(resource_folder(project, name).join("schema.ts"))
        .ok()?
        .take(DEFINITION_HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    // The name is the Manifest's declared Resource: one that is no name has no
    // definition the program wrote.
    fingerprint_in(
        &String::from_utf8_lossy(&head),
        &crate::resource_name::ResourceName::new(name).ok()?,
    )
}

/// The Manifest's name as an Application's: the SDK's tooling checks it,
/// and a name it gave that the platform does not take ends the deploy.
fn manifest_name(manifest: &Manifest) -> Result<ApplicationName, Ending> {
    ApplicationName::new(&manifest.name).map_err(|_| {
        tool_failed(
            "the SDK's tooling (manifest)",
            "gave a name the platform does not take",
            &WHO,
        )
    })
}

/// Step 4: the Application of the Manifest's name, when there is one, of
/// which the User must be a Contributor; and its latest Version's
/// migrations, which are the ones applied (also after going back, when
/// another Version serves).
async fn application(kept: &Kept, manifest: &Manifest) -> Result<Option<Existing>, Ending> {
    let name = &manifest_name(manifest)?;
    let application: ApplicationView<'static> = match call(
        kept,
        Method::GET,
        &ApiPath::Application(name).target(),
        None,
        &[StatusCode::OK],
    )
    .await?
    {
        Ok(json) => shaped(kept.at(), json)?,
        Err(reply) if reply.status == StatusCode::NOT_FOUND => return Ok(None),
        // It exists, and the User cannot open it: none of its Contributors
        // is named, as the API names none.
        Err(reply)
            if reply.status == StatusCode::FORBIDDEN
                && refusal_is(&reply, RefusalReason::NotShared) =>
        {
            return Err(Ending::new(
                Exit::Refused,
                RefusalReason::NotAContributor.word(),
                format!(
                    "An Application named {name} exists on the installation and is not shared with you, so you cannot deploy to it. Choose another `name` in manifest.ts (it becomes the address), commit, then run vibe deploy again; or, if that Application is meant to be this project, ask whoever maintains it to make you a Contributor. Nothing was built or sent"
                ),
            ));
        }
        Err(reply) => return Err(not_success(kept.at(), &reply)),
    };
    if !application.contributor {
        let names: Vec<String> = application
            .contributors
            .iter()
            .map(|entry| entry_words(kept, entry))
            .collect();
        // The words of entries are escaped already ([`entry_words`]).
        return Err(Ending::new(
            Exit::Refused,
            RefusalReason::NotAContributor.word(),
            format!(
                "The installation already has an Application named {name}, and you are not one of its Contributors ({}), so you cannot deploy to it. Ask one of them to make you a Contributor, or choose another `name` in manifest.ts (it becomes the address), commit, then run vibe deploy again; nothing was built or sent",
                names.join(", ")
            ),
        ));
    }
    // That one Version, read by itself: never the list of them.
    let latest = match application.latest_version {
        Some(number) => {
            let version: VersionView<'static> = shaped(
                kept.at(),
                get_signed_in(kept, &ApiPath::Version(name, number).target()).await?,
            )?;
            let migrations: Vec<Recorded> = version.migrations.to().map_err(|_| {
                super::unexpected(kept.at(), "its answer does not have the fields asked for")
            })?;
            Some(migrations)
        }
        None => None,
    };
    Ok(Some(Existing {
        application,
        latest,
    }))
}

/// What `git status --porcelain=v1 -z` names, read as it comes: the first
/// [`MAX_FILES`] paths by path order, relative to the project, and how many
/// there are in all.
struct Uncommitted {
    records: Lines,
    read: Named,
}

struct Named {
    /// The project's folder relative to the repository's top, as git gives
    /// it (`app/`, or empty).
    prefix: String,
    first: BTreeSet<String>,
    count: usize,
}

impl Named {
    fn record(&mut self, record: &str) {
        // `XY <path>`.
        let Some(path) = record.get(3..) else {
            return;
        };
        let path = path.strip_prefix(self.prefix.as_str()).unwrap_or(path);
        self.count = self.count.saturating_add(1);
        self.first.insert(path.to_owned());
        if self.first.len() > MAX_FILES {
            self.first.pop_last();
        }
    }
}

impl Sink for Uncommitted {
    fn take(&mut self, bytes: &[u8]) {
        let read = &mut self.read;
        self.records.feed(bytes, |record| read.record(record));
    }

    fn end(&mut self) {
        let read = &mut self.read;
        self.records.finish(|record| read.record(record));
    }
}

/// `git <args>` in the project: how it ended, its standard output, and its
/// words; `git-missing` when there is no `git` on the `PATH`.
async fn git(cx: &Cx<'_>, args: &[&str]) -> Result<GitRan, Ending> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let ran = run_git(cx, &args, KeptOutput::up_to(TEXT_BYTES)).await?;
    let out = ran.out.text();
    let words = cx.words(&ran.err.text(), "");
    Ok(GitRan {
        end: if ran.status.success() {
            GitEnd::Succeeded
        } else {
            GitEnd::Failed
        },
        out,
        words,
    })
}

/// How a `git` ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GitEnd {
    Succeeded,
    Failed,
}

/// What a `git` came to: how it ended, its standard output and its words.
struct GitRan {
    end: GitEnd,
    out: String,
    words: String,
}

async fn run_git<O: Sink>(
    cx: &Cx<'_>,
    args: &[&OsStr],
    out: O,
) -> Result<super::child::Ran<O, KeptOutput>, Ending> {
    cx.git(args, out, KeptOutput::up_to(TEXT_BYTES))
        .await
        .map_err(|error| {
            let found = if error.kind() == ErrorKind::NotFound {
                "there is no git on the PATH".to_owned()
            } else {
                format!("git cannot be started ({error})")
            };
            Ending::new(
                Exit::Failed,
                "git-missing",
                format!(
                    "vibe deploy needs git, to send the commit the project is at and to see that everything is committed, and {found}: install git and put it on the PATH, then run vibe deploy again"
                ),
            )
        })
}

/// Step 2: the project is in a repository with a commit, and nothing of
/// its folder is uncommitted; the commit `HEAD` names.
async fn committed(cx: &Cx<'_>) -> Result<String, Ending> {
    let not_a_repository = |why: &str| {
        Ending::theirs(
            Exit::Failed,
            "not-a-repository",
            &format!(
                "the project is not in a Git repository with a commit ({why}): a deploy sends the commit the project is at. Make it one (git init, then commit everything), then run vibe deploy again"
            ),
        )
    };
    let found = git(cx, &["rev-parse", "--show-prefix"]).await?;
    if found.end == GitEnd::Failed {
        return Err(not_a_repository(&format!("git says: {}", found.words)));
    }
    let prefix = found
        .out
        .strip_suffix('\n')
        .unwrap_or(&found.out)
        .to_owned();
    let found = git(cx, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).await?;
    if found.end == GitEnd::Failed {
        return Err(not_a_repository("the repository has no commit yet"));
    }
    let head = found.out.trim().to_owned();
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Ending::new(
            Exit::Failed,
            "not-a-repository",
            "the repository's commits are not named by 40 hex digits (a SHA-256 repository?), and the platform records a commit by them: deploy from a repository with SHA-1 commits"
                .into(),
        ));
    }
    let status = [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
        "--",
        ".",
    ];
    let args: Vec<&OsStr> = status.iter().map(OsStr::new).collect();
    let sink = Uncommitted {
        records: Lines::records_of_at_most(GIT_RECORD_BYTES),
        read: Named {
            prefix,
            first: BTreeSet::new(),
            count: 0,
        },
    };
    let ran = run_git(cx, &args, sink).await?;
    if !ran.status.success() {
        return Err(Ending::theirs(
            Exit::Failed,
            "failed",
            &format!(
                "git status {} ({}): look at what git says, then run vibe deploy again",
                ended(ran.status),
                cx.words(&ran.err.text(), "")
            ),
        ));
    }
    let named = ran.out.read;
    if named.count > 0 {
        return Err(uncommitted(&named));
    }
    Ok(head.to_ascii_lowercase())
}

fn uncommitted(named: &Named) -> Ending {
    let files: Vec<&str> = named.first.iter().map(String::as_str).collect();
    let more = named.count.saturating_sub(files.len());
    let and_more = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    let message = format!(
        "files of the project are not committed (changed, staged, removed or untracked): {}{and_more}. A deploy sends the commit the project is at, so everything must be committed: commit them (or add what is not part of the Application to .gitignore), then run vibe deploy again; nothing was sent",
        files.join(", ")
    );
    detailed(
        Exit::Failed,
        "uncommitted-changes",
        &message,
        UncommittedChanges {
            files: files.iter().map(|file| Cow::Borrowed(*file)).collect(),
            more: (more > 0).then_some(more),
        },
        format!("{}\n", Theirs::from(message.as_str())),
    )
}

/// The migrations of `migrations/`, in the journal's order (none without a
/// journal), read to [`MAX_VERSION_BYTES`] in all.
pub(super) fn project_migrations(
    project: &Path,
    who: &Who,
) -> Result<Vec<ProjectMigration>, Ending> {
    let folder = project.join("migrations");
    let unreadable = |what: String| {
        Ending::theirs(
            Exit::Failed,
            "migrations-unreadable",
            &format!(
                "{what}: the migrations cannot be read. Bring migrations/ back as it was last committed (migrations are never edited by hand), then run {} again",
                who.command
            ),
        )
    };
    let journal = match File::open(folder.join("meta").join("_journal.json")) {
        Ok(file) => drizzle::journal_bytes(file)
            .map_err(|e| {
                unreadable(format!(
                    "migrations/meta/_journal.json cannot be read ({e})"
                ))
            })?
            .ok_or_else(|| unreadable("migrations/meta/_journal.json is too large".into()))?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(unreadable(format!(
                "migrations/meta/_journal.json cannot be read ({error})"
            )));
        }
    };
    let journal: Journal = crate::open::read(&journal).map_err(|e| {
        unreadable(format!(
            "migrations/meta/_journal.json is not a journal ({e})"
        ))
    })?;
    let mut left = u64::try_from(MAX_VERSION_BYTES).unwrap_or(u64::MAX);
    let mut migrations = Vec::with_capacity(journal.entries.len());
    for entry in journal.entries {
        let shown = format!("migrations/{}.sql", entry.tag);
        let bytes = drizzle::read_bounded(&folder.join(format!("{}.sql", entry.tag)), left)
            .map_err(|e| unreadable(format!("{shown} cannot be read ({e})")))?
            .ok_or_else(|| too_large(who))?;
        left = left.saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        let sql = String::from_utf8(bytes)
            .map_err(|_| unreadable(format!("{shown} is not UTF-8 text")))?;
        migrations.push(ProjectMigration {
            name: entry.tag,
            sql,
        });
    }
    Ok(migrations)
}

fn too_large(who: &Who) -> Ending {
    let mib = MAX_VERSION_BYTES / (1024 * 1024);
    let message = if who.command == WHO.command {
        format!(
            "the Version (its bundle and its migrations together) is larger than the {mib} MiB the installation takes, so nothing was sent: make the bundle smaller (fewer or smaller packages imported), then run vibe deploy again"
        )
    } else {
        format!(
            "the project's Version (its bundle and its migrations together) is larger than the {mib} MiB an installation takes, so the local run does not run it either: make the bundle smaller (fewer or smaller packages imported, less text in the code), then run {} again",
            who.command
        )
    };
    Ending::new(Exit::Failed, RefusalReason::TooLarge.word(), message)
}

/// Step 7: no migration this Version adds destroys data, as
/// [`data_loss::decide`] decides it with rows; else `data-loss`.
fn loses_nothing(
    project: &Path,
    migrations: &[ProjectMigration],
    added: &[&ProjectMigration],
) -> Result<(), Ending> {
    let meta = project.join("migrations").join("meta");
    let mut stopping = Vec::new();
    for migration in added {
        let statements = migration_text::parsed(&migration.sql).map_err(|refused| {
            Ending::theirs(
                Exit::Failed,
                "migration-unparseable",
                &format!(
                    "migrations/{}.sql cannot be read by Postgres's parser, from line {}{}: correct it (if you wrote it by hand) or bring migrations/ back as it was last committed, then run vibe deploy again; nothing was sent",
                    migration.name,
                    refused.line,
                    refused.words.map(|w| format!(" ({w})")).unwrap_or_default()
                ),
            )
        })?;
        let previous = migrations
            .iter()
            .position(|m| m.name == migration.name)
            .and_then(|at| at.checked_sub(1))
            .and_then(|at| migrations.get(at));
        let decision = data_loss::decide(
            &migration.sql,
            &statements,
            || {
                let number = drizzle::number_of(&previous?.name)?;
                drizzle::read_bounded(
                    &meta.join(format!("{number}_snapshot.json")),
                    drizzle::MAX_SNAPSHOT_BYTES,
                )
                .ok()
                .flatten()
            },
            Rows::Counted,
        );
        if !decision.destroyed.is_empty() {
            stopping.push((migration.name.as_str(), decision));
        }
    }
    if stopping.is_empty() {
        return Ok(());
    }
    let mut lost = Vec::new();
    let mut items = Vec::new();
    let mut text = String::new();
    for (name, decision) in &stopping {
        let all: Vec<&Destroyed> = decision.destroyed.iter().collect();
        lost.push(format!("{name}: {}", data_loss::lost(&all)));
        let statements = data_loss::destroying(&decision.destroyed, &decision.statements);
        text.push_str(&format!(
            "The statements of {} that destroy it:\n",
            Theirs::from(*name)
        ));
        for statement in &statements {
            data_loss::push_statement(&mut text, statement);
        }
        // Cloned once, at the end of a command that stops.
        items.push(MigrationLoss {
            migration: Cow::Borrowed(name),
            destroys: all.iter().map(|d| d.destroys.clone()).collect(),
            statements: statements.into_iter().map(Cow::Borrowed).collect(),
        });
    }
    let message = format!(
        "A migration this Version adds destroys data, and the Application already has a Version, so the rows are there now: this is asked again at deploy, even when vibe generate was allowed to write it, and nothing was sent. {}",
        data_loss::ask_the_builder(&lost.join("; "), "vibe deploy")
    );
    let text = format!("{}\n{text}", Theirs::from(message.as_str()));
    let shown = error_done(
        "data-loss",
        &message,
        DataLossMigrations { migrations: items },
        text,
    );
    Err(match shown {
        Ok(shown) => Ending::detailed(Exit::Refused, "data-loss", &message, shown),
        Err(error) => Ending::from(error),
    })
}

/// Step 8: the latest Version's migrations are the beginning of the
/// project's, by name and by the SHA-256 of their text.
fn continues(latest: &[Recorded], migrations: &[ProjectMigration]) -> Result<(), Ending> {
    for (at, recorded) in latest.iter().enumerate() {
        let ours = migrations.get(at);
        let why = match ours {
            None => format!(
                "the Application's latest Version has the migration {}, which migrations/ does not have",
                recorded.name
            ),
            Some(ours) if ours.name != recorded.name => format!(
                "the latest Version's migration number {} is {}, and the project's is {}",
                at.saturating_add(1),
                recorded.name,
                ours.name
            ),
            Some(ours) if crate::hex::sha256(ours.sql.as_bytes()) != recorded.sha256 => {
                format!(
                    "the migration {} differs from the one the latest Version has (its text changed since it was deployed)",
                    recorded.name
                )
            }
            Some(_) => continue,
        };
        return Err(Ending::theirs(
            Exit::Failed,
            RefusalReason::MigrationsDiverged.word(),
            &format!(
                "The project's migrations do not continue the Application's latest Version's (its migrations are the ones applied, also after going back): {why}. Bring migrations/ in line with the repository's history (a deployed migration is never changed or removed; another Contributor's migrations may not be pulled into your copy yet: git pull), then run vibe deploy again; nothing was sent"
            ),
        ));
    }
    Ok(())
}

/// What the SDK's tooling made of the project: the bundle, or the errors
/// that kept it from building.
pub(super) enum Bundled {
    /// The bundle, at most [`MAX_VERSION_BYTES`].
    Built(String),
    /// esbuild could not bundle it: its words and its errors (at most
    /// [`MAX_BUILD_ERRORS`]).
    BuildFailed {
        said: Option<String>,
        errors: Vec<Open>,
    },
}

/// The ending of a project that does not build.
pub(super) fn build_failed(said: Option<&str>, errors: Vec<Open>, who: &Who) -> Ending {
    let said = said.unwrap_or("The project does not build");
    // A deploy checked the types and sends nothing; the local run
    // builds what is there, committed or not.
    let next = if who.command == WHO.command {
        "It type-checks, and esbuild cannot bundle it: correct what the errors name (an import of a package that is not installed, or of one that runs only on Node), commit, then run vibe deploy again; nothing was sent".to_owned()
    } else {
        format!(
            "esbuild cannot bundle it: correct what the errors name (an import of a package that is not installed, or of one that runs only on Node), then run {} again",
            who.command
        )
    };
    let message = format!("{said}. {next}");
    detailed(
        Exit::Failed,
        "build-failed",
        &message,
        BuildFailed { errors },
        format!("{}\n", Theirs::from(message.as_str())),
    )
}

/// The SDK's tooling's `bundle`, with the bundle's source map written to
/// `map` when one is given (on the Builder's machine, never sent:
/// blackbox/CONTRACT.md, "A Version is made only of a bundle that loads").
pub(super) async fn bundled(
    cx: &Cx<'_>,
    packages: &check::Packages,
    map: Option<&Path>,
    who: &Who,
) -> Result<Bundled, Ending> {
    let mut args = vec![
        packages.tooling.as_os_str(),
        OsStr::new("bundle"),
        cx.project.as_os_str(),
    ];
    if let Some(map) = map {
        args.push(OsStr::new("--map"));
        args.push(map.as_os_str());
    }
    let ran = cx
        .run(
            &args,
            KeptOutput::up_to(MAX_VERSION_BYTES),
            KeptOutput::up_to(TEXT_BYTES),
        )
        .await
        .map_err(|error| tool_failed("node", &format!("cannot be started ({error})"), who))?;
    match ran.status.code() {
        Some(0) if ran.out.over => Err(too_large(who)),
        Some(0) => String::from_utf8(ran.out.into_bytes())
            .map(Bundled::Built)
            .map_err(|_| {
                tool_failed(
                    "the SDK's tooling (bundle)",
                    "wrote a bundle that is not UTF-8",
                    who,
                )
            }),
        Some(2) => {
            let answer: Option<BundleAnswer> = Open::read(ran.out.bytes())
                .ok()
                .and_then(|open| open.to_object::<BundleAnswer>().ok());
            let Some(BundleAnswer {
                error: Some(error), ..
            }) = answer
            else {
                return Err(tool_failed(
                    "the SDK's tooling (bundle)",
                    "ended with 2 without an answer it understands",
                    who,
                ));
            };
            let mut errors = error.errors;
            errors.truncate(MAX_BUILD_ERRORS);
            Ok(Bundled::BuildFailed {
                said: error.message,
                errors,
            })
        }
        _ => Err(tool_failed(
            "the SDK's tooling (bundle)",
            &format!(
                "{} without a bundle ({})",
                ended(ran.status),
                cx.words(&ran.err.text(), "")
            ),
            who,
        )),
    }
}

/// What the SDK's tooling answers to `bundle` when it ended with `2`: its
/// `error`, an object (anything else is no answer it understands).
#[derive(Default, Deserialize)]
struct BundleAnswer {
    #[serde(default, deserialize_with = "bundle_error")]
    error: Option<BundleError>,
}

/// The `error` of a [`BundleAnswer`]: only an object is one.
fn bundle_error<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BundleError>, D::Error> {
    Ok(Open::deserialize(deserializer)?
        .to::<crate::open::ObjectOnly<BundleError>>()
        .ok()
        .map(|only| only.0))
}

/// What the bundler found: its words, and its errors as it gave them.
#[derive(Default, Deserialize)]
struct BundleError {
    #[serde(default, deserialize_with = "lenient")]
    message: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    errors: Vec<Open>,
}

/// The Version's body, at most [`MAX_VERSION_BYTES`].
pub(super) fn body(
    bundle: &str,
    manifest: &Manifest,
    git_commit: &str,
    migrations: &[ProjectMigration],
    structures: &BTreeMap<String, Fingerprint>,
    statics: Option<&Statics>,
    who: &Who,
) -> Result<Bytes, Ending> {
    // The one copy of what is sent: the bundle and the migrations, written
    // once, as the request's body. The Declared access is copied from the
    // Manifest, as the tooling made it, once per deploy.
    let body = serde_json::to_vec(&VersionBody {
        bundle,
        declared_access: manifest.declared_access.clone(),
        git_commit,
        migrations: migrations
            .iter()
            .map(|m| MigrationBody {
                name: &m.name,
                sql: &m.sql,
            })
            .collect(),
        structures,
        static_files: statics.map(|statics| StaticBody {
            not_found: statics.not_found,
            files: statics
                .files
                .iter()
                .map(|file| StaticFileBody {
                    path: &file.path,
                    sha256: file.digest.as_str(),
                    size: file.size,
                })
                .collect(),
        }),
    })
    .map_err(|_| tool_failed(who.command, "cannot write the Version as JSON", who))?;
    if body.len() > MAX_VERSION_BYTES {
        return Err(too_large(who));
    }
    Ok(Bytes::from(body))
}

/// The Application created: `POST /v1/applications`.
async fn create(ready: &Ready) -> Result<ApplicationView<'static>, Ending> {
    let kept = &ready.kept;
    let body = serde_json::to_vec(&CreateApplicationBody {
        name: &ready.name,
        description: ready.description.as_deref(),
    })
    .map_err(|_| tool_failed("vibe deploy", "cannot write the Application as JSON", &WHO))?;
    let made = call(
        kept,
        Method::POST,
        &ApiPath::Applications.target(),
        Some(Bytes::from(body)),
        &[StatusCode::CREATED],
    )
    .await?
    .map_err(|reply| not_success(kept.at(), &reply))?;
    shaped(kept.at(), made)
}

/// Whether `reply` is the API's refusal with this `reason`.
fn refusal_is(reply: &client::Reply, reason: RefusalReason) -> bool {
    refusal(reply).is_some_and(|refusal| refusal.is(reason))
}

/// What `POST .../versions` answers.
#[derive(Deserialize)]
struct SentVersion {
    number: u64,
}

/// The Application created when there is none, then the Version sent.
async fn send(ready: &Ready, creating: &Cell<Origin>) -> Result<Done, Ending> {
    let kept = &ready.kept;
    let (application, created) = match &ready.existing {
        Some(_) => (None, Origin::Existing),
        None => (Some(create(ready).await?), Origin::Created),
    };
    creating.set(created);
    // The files before the Version: the installation is asked which it
    // lacks, and each of those is sent, one at a time.
    let sent_static = match &ready.statics {
        Some(statics) => Some(send_files(ready, statics).await?),
        None => None,
    };
    let application = match (&application, &ready.existing) {
        (Some(made), _) => made,
        (None, Some(existing)) => &existing.application,
        (None, None) => return Err(tool_failed("vibe deploy", "has no Application", &WHO)),
    };
    let reply = client::send_waiting(
        &kept.at(),
        Method::POST,
        &ApiPath::Versions(&ready.name).target(),
        Sign::Credential(&kept.credential),
        // A cheap clone: `Bytes` shares the one body.
        Some(Bytes::clone(&ready.body)),
        SEND_TIMEOUT,
    )
    .await
    .map_err(|failure| match failure {
        Failure::Unreachable(why) | Failure::Unexpected(why) => {
            maybe_live(Unsure::Unreachable, &why)
        }
        // The handshake failed, or the authorities could not be read:
        // nothing of the Version was sent.
        refused @ (Failure::Certificate(_) | Failure::CaFile(_)) => {
            super::failed(kept.at(), refused)
        }
    })?;
    let serving = ready
        .existing
        .as_ref()
        .and_then(|existing| existing.application.serving_version);
    match reply.status {
        StatusCode::CREATED => creating.set(Origin::Existing),
        StatusCode::UNAUTHORIZED => return Err(sign_in_expired(kept)),
        StatusCode::UNPROCESSABLE_ENTITY => {
            if let Some(ending) = load_refused(ready, &reply).await {
                return Err(ending);
            }
            return Err(refused(kept, &reply, serving));
        }
        _ => return Err(refused(kept, &reply, serving)),
    }
    let Some(sent) = reply
        .json
        .and_then(|body| body.to_object::<SentVersion>().ok())
    else {
        return Err(Ending::new(
            Exit::Failed,
            "unexpected",
            format!(
                "the Version was taken and went live, but the installation's answer could not be read for its number: look with vibe applications ({}), and tell the Builder",
                ready.name
            ),
        ));
    };
    deployed(
        ready,
        application,
        created,
        sent.number,
        sent_static.as_ref(),
    )
}

/// The files the installation lacks for the Application's name, asked after
/// and sent, one at a time and each in the time of a Version's send.
async fn send_files(ready: &Ready, statics: &Statics) -> Result<StaticOutput, Ending> {
    let kept = &ready.kept;
    // Each digest once, in the listing's order: files with the same bytes
    // are one file.
    let mut asked: Vec<&Carried> = Vec::new();
    let mut seen = BTreeSet::new();
    for file in &statics.files {
        if seen.insert(file.digest.as_str()) {
            asked.push(file);
        }
    }
    let mut lacking: BTreeSet<String> = BTreeSet::new();
    for group in asked.chunks(crate::static_site::MAX_FILES) {
        let body = serde_json::to_vec(&StaticAskedIn {
            sha256: crate::bounded::AtMost(
                group
                    .iter()
                    .map(|file| file.digest.as_str().to_owned())
                    .collect(),
            ),
        })
        .map_err(|_| {
            tool_failed(
                "vibe deploy",
                "cannot write the files asked for as JSON",
                &WHO,
            )
        })?;
        let answer = call(
            kept,
            Method::POST,
            &ApiPath::StaticMissing(&ready.name).target(),
            Some(Bytes::from(body)),
            &[StatusCode::OK],
        )
        .await?
        .map_err(|reply| files_refused(kept, &reply))?;
        let missing: StaticMissingView<'static> = shaped(kept.at(), answer)?;
        lacking.extend(missing.missing.iter().map(|digest| digest.to_string()));
    }
    let mut sent = 0usize;
    let mut bytes_sent = 0u64;
    for file in asked
        .iter()
        .filter(|file| lacking.contains(file.digest.as_str()))
    {
        let bytes = std::fs::read(&file.on_disk).map_err(|error| {
            Ending::new(
                Exit::Failed,
                "project-file",
                format!(
                    "the static file {} cannot be read ({error}): make it readable by you, then run vibe deploy again",
                    Theirs::from(file.path.as_str())
                ),
            )
        })?;
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let reply = client::send_waiting(
            &kept.at(),
            Method::PUT,
            &ApiPath::StaticFile {
                application: &ready.name,
                sha256: file.digest.as_str(),
            }
            .target(),
            Sign::Credential(&kept.credential),
            Some(Bytes::from(bytes)),
            SEND_TIMEOUT,
        )
        .await
        .map_err(|failure| match failure {
            Failure::Unreachable(why) | Failure::Unexpected(why) => Ending::new(
                Exit::Failed,
                Unsure::Unreachable.word(),
                format!(
                    "no answer the tool understands came back for the static file {} ({why}): look with vibe applications before deploying again",
                    Theirs::from(file.path.as_str())
                ),
            ),
            refused @ (Failure::Certificate(_) | Failure::CaFile(_)) => {
                super::failed(kept.at(), refused)
            }
        })?;
        match reply.status {
            StatusCode::CREATED | StatusCode::OK => {
                sent += 1;
                bytes_sent = bytes_sent.saturating_add(size);
            }
            StatusCode::UNAUTHORIZED => return Err(sign_in_expired(kept)),
            _ => return Err(files_refused(kept, &reply)),
        }
    }
    Ok(StaticOutput {
        files: statics.files.len(),
        sent,
        bytes_sent,
    })
}

/// What the installation answered to the files' calls instead of taking
/// them: its reason and message, and the exit code `1` of a failure of the
/// files' own (`413`, a digest that is not the bytes'), `3` as for any other
/// refusal.
fn files_refused(kept: &Kept, reply: &client::Reply) -> Ending {
    let mut ending = not_success(kept.at(), reply);
    let own = refusal(reply)
        .and_then(|refusal| RefusalReason::of(&refusal.reason))
        .is_some_and(|reason| {
            matches!(
                reason,
                RefusalReason::TooLarge | RefusalReason::Sha256Mismatch
            )
        });
    if own {
        ending.code = Exit::Failed.number();
    }
    ending
}

/// The installation's refusal of the bundle's load, placed in the project;
/// none when the answer is no such refusal.
async fn load_refused(ready: &Ready, reply: &client::Reply) -> Option<Ending> {
    let refusal = refusal(reply)?;
    let Extras::Load(members) = &refusal.extras else {
        return None;
    };
    let reason = RefusalReason::of(&refusal.reason).and_then(crate::load::load_reason)?;
    let cx = Cx::new(&ready.project, &ready.own, &WHO);
    let mapper = super::load::Mapper {
        cx: &cx,
        tooling: &ready.tooling,
        map: ready.map.as_deref(),
    };
    Some(super::load::refused(&mapper, reason, &refusal.message, members).await)
}

/// What the installation answered instead of the Version.
fn refused(kept: &Kept, reply: &client::Reply, serving: Option<u64>) -> Ending {
    let refusal = refusal(reply);
    let reason = refusal
        .as_ref()
        .and_then(|refusal| RefusalReason::of(&refusal.reason));
    // Whether the answer carried a reason at all, a word of a newer server
    // included: the exit code of a conflict or a too large Version does not
    // depend on knowing the word (exit codes are contract).
    let carried = refusal.is_some();
    match (reply.status, reason) {
        (StatusCode::UNPROCESSABLE_ENTITY, Some(RefusalReason::MigrationFailed)) => {
            let failed = match refusal.map(|refusal| refusal.extras) {
                Some(Extras::MigrationFailed(failed)) => failed,
                _ => MigrationFailed::default(),
            };
            let serving = serving
                .map(|n| format!(" Version {n} goes on serving."))
                .unwrap_or_default();
            let MigrationFailed {
                migration,
                code,
                database_message: database,
            } = &failed;
            let message = format!(
                "The migration {migration} failed in the Application's own database: {database} (SQLSTATE {code}). Nothing was changed: the Application's own database is as it was.{serving} The rows already there may not fit what the migration does (a column made NOT NULL over rows without a value, say): tell the Builder, correct src/db/schema.ts or the migration while it is not deployed, commit, then run vibe deploy again"
            );
            detailed_refusal(
                RefusalReason::MigrationFailed.word(),
                &message,
                Extras::MigrationFailed(failed),
            )
        }
        (StatusCode::UNPROCESSABLE_ENTITY, Some(RefusalReason::MigrationRefused)) => {
            let (said, refused) = match refusal {
                Some(Refusal {
                    message,
                    extras: Extras::MigrationRefused(refused),
                    ..
                }) => (message, refused),
                Some(Refusal { message, .. }) => (message, MigrationRefused::default()),
                None => (String::new(), MigrationRefused::default()),
            };
            let ended = if said.ends_with('.') { "" } else { "." };
            let message = format!(
                "The installation refused the Version: {said}{ended} Correct the migration while it is not deployed, commit, then run vibe deploy again"
            );
            detailed_refusal(
                RefusalReason::MigrationRefused.word(),
                &message,
                Extras::MigrationRefused(refused),
            )
        }
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(RefusalReason::StaticRefused | RefusalReason::StaticFileMissing),
        ) => {
            // A Version made by another hand, or a file removed in between:
            // not a person's to decide.
            let mut ending = not_success(kept.at(), reply);
            ending.code = Exit::Failed.number();
            ending
        }
        (StatusCode::CONFLICT | StatusCode::PAYLOAD_TOO_LARGE, _) if carried => {
            // Not a person's to decide: a failure of the Version's own.
            let mut ending = not_success(kept.at(), reply);
            ending.code = Exit::Failed.number();
            ending
        }
        _ => not_success(kept.at(), reply),
    }
}

/// A refusal with members of its own beside the reason and the message: an
/// ending of `code` whose words are `message` and whose JSON is the envelope
/// with `extras`.
pub(super) fn detailed(
    code: Exit,
    reason: &str,
    message: &str,
    extras: impl Serialize,
    text: String,
) -> Ending {
    match error_done(reason, message, extras, text) {
        Ok(shown) => Ending::detailed(code, reason, message, shown),
        Err(error) => Ending::from(error),
    }
}

/// A refusal of the installation's (or of the local run's, which says the
/// same) with `extras` beside the reason and the message.
pub(super) fn detailed_refusal(reason: &str, message: &str, extras: impl Serialize) -> Ending {
    detailed(
        Exit::Failed,
        reason,
        message,
        extras,
        format!("{}\n", Theirs::from(message)),
    )
}

/// What a deploy that went live prints.
fn deployed(
    ready: &Ready,
    application: &ApplicationView<'_>,
    created: Origin,
    number: u64,
    static_files: Option<&StaticOutput>,
) -> Result<Done, Ending> {
    // A deploy is by a Contributor, to whom it is always answered.
    let shared_with = application.shared_with.as_deref().unwrap_or(&[]);
    let words = |text: &str| Theirs::from(text).to_string();
    let disabled = application.disabled.is_some();
    let mut text = if disabled {
        // Never that it is served: it is not, until it is enabled.
        format!(
            "Deployed {} as Version {number}: a Platform administrator has disabled the Application, so {} answers that it is disabled until a Platform administrator enables it",
            words(&ready.name),
            words(&application.address)
        )
    } else {
        format!(
            "Deployed {}: it is live at {} as Version {number}",
            words(&ready.name),
            words(&application.address)
        )
    };
    text.push_str(if created == Origin::Created {
        ", in an Application this deploy created.\n"
    } else {
        ".\n"
    });
    let disabled_warning = disabled.then(|| super::disabled_warning(&ready.name));
    let warnings: Vec<&Notice> = ready.warnings.iter().chain(&disabled_warning).collect();
    if ready.added.is_empty() {
        text.push_str("It applied no migration.\n");
    } else {
        text.push_str(&format!(
            "It applied the migrations {}.\n",
            words(&ready.added.join(", "))
        ));
    }
    if let Some(statics) = static_files {
        let s = if statics.files == 1 { "" } else { "s" };
        text.push_str(&format!(
            "The Version has {} static file{s}; this deploy sent {} of them ({} bytes).\n",
            statics.files, statics.sent, statics.bytes_sent
        ));
    }
    text.push_str(&visible_to_words(
        &ready.kept,
        &ready.name,
        &Theirs::from(&*application.address),
        &application.contributors,
        Some(shared_with),
    ));
    let notes: Vec<&Notice> = ready.notes.iter().collect();
    for (title, items) in [("Warnings", &warnings), ("Notes", &notes)] {
        if items.is_empty() {
            continue;
        }
        text.push_str(&format!("{title}:\n"));
        for item in items {
            text.push_str(&format!("  - {}: {}\n", item.reason, words(&item.message)));
        }
    }
    Ok(Done::of(
        &DeployOutput {
            address: &application.address,
            application: &ready.name,
            created: created == Origin::Created,
            disabled: &application.disabled,
            git_commit: &ready.git_commit,
            migrations_applied: &ready.added,
            notes: &ready.notes,
            pulled: &ready.pulled,
            static_files,
            structures: &ready.structures,
            version: number,
            visible_to: VisibleTo {
                contributors: &application.contributors,
                shared_with: Some(shared_with),
            },
            warnings: &warnings,
        },
        text,
    )?)
}

/// What `vibe deploy --json` prints once the Version is live.
#[derive(Serialize)]
struct DeployOutput<'a> {
    address: &'a str,
    application: &'a ApplicationName,
    created: bool,
    /// Null when the Application is not disabled.
    disabled: &'a Option<DisabledView<'a>>,
    git_commit: &'a str,
    migrations_applied: &'a [String],
    notes: &'a [Notice],
    pulled: &'a [PulledResource],
    /// Only when the Manifest has `static`.
    #[serde(rename = "static", skip_serializing_if = "Option::is_none")]
    static_files: Option<&'a StaticOutput>,
    structures: &'a BTreeMap<String, Fingerprint>,
    version: u64,
    visible_to: VisibleTo<'a>,
    warnings: &'a [&'a Notice],
}

#[cfg(test)]
mod view_tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::super::shaped;
    use crate::api::wire::{ApplicationView, CreateApplicationBody, Recorded, VersionView};

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    /// The Application a deploy asks for, as the API answers it, and the
    /// migrations of its latest Version, read from the stored member.
    #[test]
    fn the_application_and_its_latest_versions_migrations_are_read_as_the_apis_types() {
        let application: ApplicationView<'static> = shaped(
            at(),
            json!({"name": "shop", "description": null, "address": "shop.example.test",
                "contributors": [], "shared_with": [], "contributor": true,
                "serving_version": 2, "latest_version": 3, "created_by": "u0",
                "created_at": "2026-01-01T00:00:00.000000Z", "disabled": null}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(
            (
                application.contributor,
                application.latest_version,
                application.disabled
            ),
            (true, Some(3), None)
        );
        let version: VersionView<'static> = shaped(
            at(),
            json!({"application": "shop", "number": 3, "declared_access": {"resources": {}},
                "git_commit": "abc", "bundle_sha256": "ff",
                "migrations": [{"name": "0001_a", "sha256": "cd"}], "structures": {},
                "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z"}),
        )
        .unwrap_or_else(|_| unreachable!());
        let migrations: Vec<Recorded> = version.migrations.to().unwrap_or_default();
        assert_eq!(migrations.len(), 1);
        assert_eq!(migrations[0].name, "0001_a");
        // Migrations that are not a list of `{ name, sha256 }` are not
        // read; the Version itself still is.
        let odd: VersionView<'static> = shaped(
            at(),
            json!({"application": "shop", "number": 3, "declared_access": {},
                "git_commit": "abc", "bundle_sha256": "ff", "migrations": [1],
                "structures": {}, "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z"}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(odd.migrations.to::<Vec<Recorded>>().is_err());
    }

    #[test]
    fn what_is_not_an_application_is_unexpected() {
        for wire in [json!({"address": "a"}), json!([]), json!(null), json!("x")] {
            let ending = shaped::<ApplicationView<'static>>(at(), wire)
                .err()
                .unwrap_or_else(|| unreachable!());
            assert_eq!(
                (ending.reason.as_str(), ending.code),
                ("unexpected-answer", 1)
            );
        }
    }

    #[test]
    fn the_application_is_created_with_a_name_and_a_description_or_null() {
        let body = |description| {
            serde_json::to_string(&CreateApplicationBody {
                name: "shop",
                description,
            })
            .unwrap_or_default()
        };
        assert_eq!(body(Some("d")), r#"{"name":"shop","description":"d"}"#);
        assert_eq!(body(None), r#"{"name":"shop","description":null}"#);
    }

    /// An Application that is disabled, and one that has no Version
    /// serving, as the API's own type writes them, are read back as they
    /// were written.
    #[test]
    fn a_disabled_application_and_one_serving_no_version_are_read_as_written() {
        for (serving, disabled) in [(None, true), (Some(2), false), (None, false)] {
            let written = ApplicationView::sample(serving, disabled);
            let wire = serde_json::to_value(&written).unwrap_or_default();
            let read: ApplicationView<'static> =
                shaped(at(), wire).unwrap_or_else(|_| unreachable!());
            assert_eq!(read, written);
        }
    }
}

#[cfg(test)]
mod refusal_tests {
    use hyper::StatusCode;
    use serde_json::{Value, json};

    use super::super::client::{Reply, Route};
    use super::super::credential_file::{Kept, Secret};
    use super::super::theirs::Theirs;
    use super::refused;
    use crate::answer::RefusalReason;

    fn kept() -> Kept {
        Kept {
            domain: "example.test".to_owned(),
            route: Route::Plain(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
            user: Theirs::from("u"),
            groups: Vec::new(),
            credential: Secret::new("a".repeat(43)).unwrap_or_else(|| unreachable!()),
            expires_at: Theirs::from("t"),
            through_browser: false,
        }
    }

    /// What a report prints with `--json`, as a value to compare.
    fn shown(done: &super::Done) -> Value {
        serde_json::to_value(&done.json).expect("a report is written")
    }

    fn refusal(status: StatusCode, json: Option<Value>) -> super::Ending {
        let json = json.map(crate::open::Open::from);
        refused(&kept(), &Reply { status, json }, Some(2))
    }

    /// A reason word this program does not know (a newer server's) still
    /// ends a conflict or a too large Version as a failure of the Version's
    /// own, exit 1, as every reason word did.
    #[test]
    fn an_unknown_word_at_409_and_413_is_exit_1_and_no_reason_is_the_usual() {
        for status in [StatusCode::CONFLICT, StatusCode::PAYLOAD_TOO_LARGE] {
            let unknown = refusal(
                status,
                Some(json!({"error": {"reason": "a-newer-word", "message": "m"}})),
            );
            assert_eq!(unknown.reason.as_str(), "a-newer-word", "{status}");
            assert_eq!(unknown.printed().0, 1, "{status}");
            let known = refusal(
                status,
                Some(json!({"error": {"reason": "migrations-diverged", "message": "m"}})),
            );
            assert_eq!(known.printed().0, 1, "{status}");
            // No reason at all is the usual not-a-success ending (what the
            // arm's `carried` guard leaves alone): the answer is unexpected.
            let bare = refusal(status, None);
            assert_eq!(bare.reason.as_str(), "unexpected-answer", "{status}");
        }
    }

    #[test]
    fn a_failed_migration_is_told_with_its_three_members() {
        let ending = refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(
                json!({"error": {"reason": "migration-failed", "message": "m",
                "migration": "0001_a", "code": "42P01", "database_message": "no such table"}}),
            ),
        );
        let (code, done) = ending.printed();
        assert_eq!(code, 1);
        assert!(done.text.contains("The migration 0001_a failed"));
        assert!(done.text.contains("no such table (SQLSTATE 42P01)"));
        assert!(done.text.contains("Version 2 goes on serving."));
        assert_eq!(
            shown(&done)["error"]["migration"],
            json!("0001_a"),
            "the tool's own JSON names the members the installation sent"
        );
    }

    /// A refusal that lost its extras still ends the same way, with empty
    /// words in their place.
    #[test]
    fn a_failed_migration_without_its_extras_has_empty_words() {
        let ending = refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"error": {"reason": "migration-failed", "message": "m"}})),
        );
        let (_, done) = ending.printed();
        assert!(done.text.contains("The migration  failed"));
        assert_eq!(shown(&done)["error"]["code"], json!(""));
    }

    #[test]
    fn a_refused_migration_names_its_rule() {
        let ending = refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(
                json!({"error": {"reason": "migration-refused", "message": "it drops",
                "migration": "0002_b", "rule": "no-drop"}}),
            ),
        );
        let (_, done) = ending.printed();
        assert!(
            done.text
                .contains("The installation refused the Version: it drops.")
        );
        assert_eq!(shown(&done)["error"]["rule"], json!("no-drop"));
        assert_eq!(shown(&done)["error"]["migration"], json!("0002_b"));
    }

    /// An answer with no `message` was told in the migration's words, each
    /// member it has kept, with exit code 1.
    #[test]
    fn a_failed_migration_without_a_message_or_with_some_extras_is_still_told() {
        let ending = refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(
                json!({"error": {"reason": "migration-failed", "migration": "0001_a",
                "database_message": "boom"}}),
            ),
        );
        assert_eq!(ending.code, 1);
        let (_, done) = ending.printed();
        assert!(done.text.contains("The migration 0001_a failed"));
        assert!(done.text.contains("boom (SQLSTATE )"));
        let wire = shown(&done);
        assert_eq!(wire["error"]["migration"], json!("0001_a"));
        assert_eq!(wire["error"]["database_message"], json!("boom"));
        assert_eq!(wire["error"]["code"], json!(""));

        let ending = refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"error": {"reason": "migration-refused", "rule": "no-drop"}})),
        );
        assert_eq!(ending.code, 1);
        let (_, done) = ending.printed();
        assert!(
            done.text
                .contains("The installation refused the Version: . Correct")
        );
        let wire = shown(&done);
        assert_eq!(wire["error"]["rule"], json!("no-drop"));
        assert_eq!(wire["error"]["migration"], json!(""));
    }

    #[test]
    fn a_refusal_is_told_by_its_reason() {
        let wire = json!({"error": {"reason": "not-shared", "message": "m"}});
        let reply = Reply {
            status: StatusCode::FORBIDDEN,
            json: Some(wire.into()),
        };
        assert!(super::refusal_is(&reply, RefusalReason::NotShared));
        assert!(!super::refusal_is(&reply, RefusalReason::NotFound));
        let no_envelope = Reply {
            status: StatusCode::FORBIDDEN,
            json: Some(json!({"error": "not-shared"}).into()),
        };
        assert!(!super::refusal_is(&no_envelope, RefusalReason::NotShared));
    }

    /// The Application a deploy created stays: its sentence, and `created`
    /// beside the reason, said by whatever ended the deploy.
    #[test]
    fn a_created_application_that_stays_says_so_in_the_error() {
        let ending = super::created_stays(
            super::Ending::new(super::Exit::Failed, "unreachable", "no answer".to_owned()),
            "app",
        );
        let (_, done) = ending.printed();
        let wire = shown(&done);
        assert_eq!(wire["error"]["created"], json!(true));
        assert!(
            wire["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("unless the Version went live"))
        );
        let ending = super::created_stays(
            super::Ending::new(super::Exit::Failed, "x", "no".to_owned()),
            "app",
        );
        let (_, done) = ending.printed();
        assert!(
            !shown(&done)["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("unless the Version went live"))
        );
    }

    #[test]
    fn what_stops_a_deploy_names_the_files_and_the_build_errors() {
        let ending = super::uncommitted(&super::Named {
            prefix: String::new(),
            first: ["a.ts".to_owned()].into_iter().collect(),
            count: 3,
        });
        let (_, done) = ending.printed();
        let wire = shown(&done);
        assert_eq!(wire["error"]["reason"], json!("uncommitted-changes"));
        assert_eq!(wire["error"]["files"], json!(["a.ts"]));
        assert_eq!(wire["error"]["more"], json!(2));
    }

    #[test]
    fn another_refusal_is_told_by_its_reason_and_what_is_no_envelope_is_unexpected() {
        let other = refusal(
            StatusCode::CONFLICT,
            Some(
                json!({"error": {"reason": RefusalReason::MigrationsDiverged.word(), "message": "m"}}),
            ),
        );
        assert_eq!(
            (other.reason.as_str(), other.code),
            (RefusalReason::MigrationsDiverged.word(), 1)
        );
        for json in [None, Some(json!({"error": "text"})), Some(json!([]))] {
            let ending = refusal(StatusCode::UNPROCESSABLE_ENTITY, json);
            assert_eq!(ending.reason, "unexpected-answer");
        }
    }
}
