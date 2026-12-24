//! `vibe deploy [--project <directory>] [--allow-data-loss] [--build-static] [--timeout
//! <seconds>] [--allow-source-upload --confirm-source <confirmation>] [--json]` (blackbox/CONTRACT.md, "Deploying").
//!
//! Project preparation shares [`Checks`] with `vibe check`. After sign-in
//! and Resource discovery, require a clean Git commit before running Node.
//! Use the checked Manifest to look up the Application and the latest
//! Version's migrations. Refresh the declared Resources previously pulled
//! by the Builder. Only those pulls can write into the project.
//!
//! Finish the checks against the updated files. Hash any static files,
//! check the added migrations for data loss, and compare the migration
//! prefix with the latest Version, even after going back. Only now can
//! the deploy request source approval, verify the pack and measure the
//! Version. If creation was approved, only its own 201 can supply the id.
//! Publish to that id, then send the receipt and the checked bundle.
//!
//! **Endings.** Everything up to the bundle is held to `--timeout` (300 s
//! without it, `deploy-timed-out`) and ended by `SIGINT`, `SIGTERM` and
//! `SIGHUP` (`interrupted`), as for `vibe check`: the future is dropped,
//! which stops every tool's process group, and the own folder is removed
//! after. Sending has separate limits: connection and answer limits for
//! create, the pushes check, Source, static queries and files, and the
//! Version; a bounded local read and size/digest check before each static
//! PUT; and a bounded positions mapping after a load refusal. An outer
//! sending fallback sits above those per-step limits, and a signal still
//! ends sending at once, reporting what is known about creation and the
//! Version.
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
use sha2::{Digest, Sha256};

use crate::answer::RefusalReason;
use crate::api::wire::{
    ApplicationView, CreateApplicationBody, DisabledView, Extras, MigrationBody, MigrationFailed,
    MigrationRefused, Recorded, Refusal, StaticAskedIn, StaticBody, StaticFileBody,
    StaticMissingView, VersionBody, VersionView,
};
use crate::api_path::ApiPath;
use crate::open::{Open, lenient};
use crate::own_db::{Mismatch, ProposedMigration, first_difference};

use super::check::{self, Checks, Found, Manifest, Registry, Stage};
use super::child::{Kept as KeptOutput, Lines, Sink};
use super::client::{self, Failure, Sign};
use super::credential_file::Kept;
use super::data_loss::{self, Destroyed, Rows};
use super::drizzle::{self, Journal};
use super::project_tools::{
    Bounded, Cx, DEFAULT_TIMEOUT, Scratch, Signals, TEXT_BYTES, Who, ended, own_folder_failed,
    tool_failed,
};
use super::pull::{By, FileState, Pull};
use super::sharing::{entry_words, visible_to_words};
use super::source::{self, Repository};
use super::static_build;
use super::theirs::Theirs;
use super::wire::{
    BuildFailed, DataLossMigrations, MigrationLoss, NoteReason, Notice, UncommittedChanges,
    VisibleTo, error_done,
};
use super::{
    Done, Ending, Exit, Output, call, get_signed_in, not_success, refusal, resource_folder, shaped,
    sign_in_expired,
};
use crate::api::wire::IdentifiedApplication;
use crate::migration_text;
use crate::registry::ApplicationName;
use crate::resources::{ResourceKind, ResourceName};
use crate::structure::{Fingerprint, fingerprint_in};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StaticSource {
    Project,
    Build,
}

/// `vibe deploy`.
#[derive(clap::Args)]
pub struct DeployArgs {
    #[command(flatten)]
    consent: source::Consent,
    /// The project to deploy; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Deploy although a migration this Version adds destroys data while the
    /// Application already has a Version. Only when the Builder has clearly
    /// said that this data may be lost.
    #[arg(long)]
    pub allow_data_loss: bool,
    /// Run the trusted commit's npm build locally and deploy its fresh public/ files.
    /// Commit package.json, package-lock.json and browser/ sources. Ignore /public/
    /// in .gitignore and untrack previous output with git rm -r --cached public.
    #[arg(long, action = clap::ArgAction::SetTrue, value_parser = clap::builder::TypedValueParser::map(clap::builder::BoolishValueParser::new(), |build| if build { StaticSource::Build } else { StaticSource::Project }))]
    build_static: StaticSource,
    /// Limit preparation to 1–3600 seconds (default: 300). Creating the
    /// Application, publishing Source, sending static files and sending the
    /// Version each have their own limits.
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

crate::tool::docs::document!(
    DeployArgs,
    "deployment",
    "Deployment and recovery",
    "Verify a commit, deploy it and check who can see it.",
    include_str!("deployment.md"),
);

/// How the deploy's messages name it.
const WHO: Who = Who {
    command: "vibe deploy",
    the: "the deploy",
    folder: "vibe-deploy",
};

/// The longest the installation may take to answer a Version, once
/// connected: its migrations run before it answers.
const SEND_TIMEOUT: Duration = Duration::from_secs(120);

/// The fixed scheduling slack added once to the sending fallback.
const SENDING_SLACK: Duration = Duration::from_secs(5);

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

pub(super) async fn deploy(args: &DeployArgs) -> Result<Done, Ending> {
    let project = check::project(args.project.as_deref(), &WHO)?;
    // In place before the first tool starts, and kept until the command
    // ends: a signal ends the work on the machine, and the sending.
    let mut signals = Signals::listen(&WHO)?;
    let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let stage = Cell::new(Stage::SignIn);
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
    let (ready, packed) = prepared?;
    // Its own ends are the requests' and local steps'; this one is above
    // them, so that only a signal ends the sending here.
    let sending = sending_fallback(&ready);
    // What `send` has established about creation and the Version's outcome:
    // kept outside the cancellable operation so an interruption still says
    // what is known and what is not.
    let progress = Progress::new();
    let mut recovery = source::Recovery::None;
    let sent = match signals
        .within(sending, send(&ready, packed, &progress, &mut recovery))
        .await
    {
        Bounded::Ended(sent) => sent,
        Bounded::TimedOut => Err(sending_stopped(
            Unsure::Unreachable,
            &format!("it did not answer within {} s", sending.as_secs()),
            &progress,
        )),
        Bounded::Interrupted(signal) => Err(sending_stopped(
            Unsure::Interrupted,
            &format!("vibe deploy was interrupted ({signal}) while sending"),
            &progress,
        )),
    };
    drop(own);
    sent.map_err(|ending| {
        let ending = recovery.warning(ending, &ready.name);
        finish_created(
            ending,
            &ready.name,
            progress.creation.get(),
            progress.version.get(),
        )
    })
}

/// What `send` has established, read after it returns or is cancelled.
struct Progress {
    /// The Application's creation.
    creation: Cell<Creation>,
    /// How far the Version submission got.
    version: Cell<VersionPhase>,
}

impl Progress {
    fn new() -> Self {
        Self {
            creation: Cell::new(Creation::Existing),
            version: Cell::new(VersionPhase::NotAttempted),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Creation {
    /// There was an Application before this deploy, or a create refusal
    /// proved this deploy made none.
    Existing,
    /// The create request may have reached the installation without an
    /// answer establishing that it was created.
    Unknown,
    /// A valid matching `201` confirmed that this deploy created it.
    Created,
    /// It was confirmed created, but a later identity check failed: the
    /// current same-name Application may not be that creation.
    CreatedOffName,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VersionPhase {
    /// No Version request may have reached the installation.
    NotAttempted,
    /// Sending the Version began; no answer has been classified yet.
    Attempted,
    /// The Version's outcome is unknown: it may or may not have gone live.
    Unknown,
    /// A refusal or pre-send failure proves the Version was not taken.
    DefiniteNotTaken,
}

words! {
    /// The endings of a deploy that cannot say whether the Version went live.
    Unsure {
        Unreachable => "unreachable",
        Interrupted => "interrupted",
    }
}

/// An ending after this deploy created the Application and its Version was
/// definitely not taken: say so, without claiming the same-name Application
/// is still there if its identity was not verified.
fn created_not_taken(ending: Ending, name: &str) -> Ending {
    let sentence = format!(
        "This deploy created the Application {name}, and its Version was not taken: it has no Version yet (nothing is at its address), and the next vibe deploy will send its first Version."
    );
    ending.amended(&sentence, "created", &true)
}

/// An ending after this deploy created the Application but its identity
/// could not be checked: do not claim the current same-name Application is
/// that creation or has no Version.
fn created_identity_unknown(ending: Ending, name: &str) -> Ending {
    let sentence = format!(
        "This deploy created the Application {name}; that confirmed creation is recorded. Its current state under that name is not verified: check vibe applications and vibe versions before deploying again."
    );
    ending.amended(&sentence, "created", &true)
}

/// An ending whose create request may have reached the installation but no
/// answer established whether the Application was created. The words name
/// only what this command did and must do, never the installation's address
/// or a guess about the current Application.
fn unknown_creation(ending: &Ending, name: &str) -> Ending {
    let message = format!(
        "The request to create the Application {name} may have reached the installation, but no answer established whether it was created: the Application may have been created. Check vibe applications before retrying. A fresh explicit confirmation is required before trying again: ask the Builder and use the new confirmation."
    );
    Ending::new(Exit::Failed, &ending.reason, message)
}

/// An ending whose answer or failure does not establish whether the
/// Version went live.
fn version_uncertain(ending: Ending) -> Ending {
    ending.with_sentence(
        "The Version may or may not have gone live: check vibe applications, vibe versions and vibe pushes before deploying again.",
        None,
    )
}

/// An ending while the Version was being sent: it may or may not have gone
/// live.
fn maybe_live(reason: Unsure, why: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        reason.word(),
        format!(
            "no answer the tool understands came back for the Version ({why}): the Version may or may not have gone live. Check vibe applications, vibe versions and vibe pushes before deploying again"
        ),
    )
}

/// The deploy was stopped by its own time limit or a signal while sending:
/// say whether it was creating the Application, sending a Version, or
/// stopped before either, so the ending only claims what is known.
fn sending_stopped(reason: Unsure, why: &str, progress: &Progress) -> Ending {
    if progress.creation.get() == Creation::Unknown {
        return Ending::new(
            Exit::Failed,
            reason.word(),
            format!("vibe deploy stopped while creating the Application ({why})"),
        );
    }
    if matches!(
        progress.version.get(),
        VersionPhase::Attempted | VersionPhase::Unknown
    ) {
        return maybe_live(reason, why);
    }
    Ending::new(
        Exit::Failed,
        reason.word(),
        format!("vibe deploy stopped while sending to the installation ({why})"),
    )
}

/// Finalize a deploy ending with what is known about creation and the
/// Version, including identity failures that only the response reveals.
fn finish_created(ending: Ending, name: &str, creation: Creation, version: VersionPhase) -> Ending {
    match creation {
        Creation::Existing => ending,
        Creation::Unknown => unknown_creation(&ending, name),
        Creation::Created | Creation::CreatedOffName => {
            let identity_failed = creation == Creation::CreatedOffName
                || ending.refused_for(RefusalReason::NotFound)
                || ending.refused_for(RefusalReason::NotAContributor)
                || ending.refused_for(RefusalReason::NotShared);
            if identity_failed {
                return created_identity_unknown(ending, name);
            }
            match version {
                VersionPhase::Attempted | VersionPhase::Unknown => ending.amended(
                    &format!(
                        "This deploy created the Application {name}; that confirmed creation is recorded."
                    ),
                    "created",
                    &true,
                ),
                VersionPhase::NotAttempted | VersionPhase::DefiniteNotTaken => {
                    created_not_taken(ending, name)
                }
            }
        }
    }
}

/// The Application of the Manifest's name, when the installation has one.
struct Existing {
    id: i64,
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

impl ProposedMigration for ProjectMigration {
    fn name(&self) -> &str {
        &self.name
    }

    fn sha256(&self) -> Cow<'_, str> {
        Cow::Owned(crate::hex::sha256(self.sql.as_bytes()))
    }
}

/// Everything needed to send the Version, made on the machine.
struct Ready {
    kept: Kept,
    name: ApplicationName,
    manifest: Manifest,
    bundle: String,
    migrations: Vec<ProjectMigration>,
    existing: Option<Existing>,
    target: source::Target,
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
    /// The project root the files sit beneath.
    root: PathBuf,
    files: Vec<Carried>,
    /// The files with distinct digests, as indices into `files`, in
    /// first-occurrence order.
    unique: Vec<usize>,
    source: StaticSource,
}

/// A static file of a deploy: where it is, and its digest and size.
struct Carried {
    path: String,
    beneath: PathBuf,
    digest: crate::static_site::Digest,
    size: u64,
}

impl Statics {
    /// The files with distinct digests, in first-occurrence order.
    fn unique_files(&self) -> impl Iterator<Item = &Carried> {
        self.unique.iter().filter_map(|at| self.files.get(*at))
    }
}

/// The outer fallback of the sending stage: every request and local step
/// `ready` can take, each at its own limit, plus one scheduling slack. All
/// arithmetic saturates.
fn sending_fallback(ready: &Ready) -> Duration {
    let request = client::CONNECT_TIMEOUT.saturating_add(client::ANSWER_TIMEOUT);
    let mut total = Duration::ZERO;
    if ready.existing.is_none() {
        // Create, then the post-create pushes check.
        total = total.saturating_add(request.saturating_mul(2));
    }
    // Source publication.
    total = total.saturating_add(request);
    if let Some(statics) = &ready.statics {
        // Files with the same digest are one unique file, sent once.
        let unique = statics.unique.len();
        let files = u32::try_from(unique).unwrap_or(u32::MAX);
        let groups =
            u32::try_from(unique.div_ceil(crate::static_site::MAX_FILES)).unwrap_or(u32::MAX);
        total = total.saturating_add(request.saturating_mul(groups));
        let each = super::static_folder::READ_TIMEOUT
            .saturating_add(client::CONNECT_TIMEOUT)
            .saturating_add(SEND_TIMEOUT);
        total = total.saturating_add(each.saturating_mul(files));
    }
    // The Version.
    total = total.saturating_add(client::CONNECT_TIMEOUT.saturating_add(SEND_TIMEOUT));
    if ready.map.is_some() {
        total = total.saturating_add(super::load::MAPPING_TIMEOUT);
    }
    total.saturating_add(SENDING_SLACK)
}

/// What `vibe deploy --json` says of the static files: `static`, only when
/// the Manifest has it.
#[derive(Serialize)]
struct StaticOutput {
    files: usize,
    sent: usize,
    bytes_sent: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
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
) -> Result<(Ready, source::Packed), Ending> {
    let check::SignedIn {
        kept,
        registry,
        source_installation,
    } = check::signed_in().await?;
    let installation = source_installation.ok_or_else(source::unavailable)?;
    let cx = Cx::new(project, own, &WHO);
    stage.set(Stage::Git);
    let repo = Repository::open(project, own).await?;
    let git_commit = committed(&cx, &repo).await?;
    let inputs = match args.build_static {
        StaticSource::Project => None,
        StaticSource::Build => {
            stage.set(Stage::StaticBuild);
            Some(static_build::Inputs::read(&cx, &repo).await?)
        }
    };

    let checks = Checks::begin(&cx, &WHO, stage, &registry).await?;
    let existing = match checks.manifest() {
        Some(manifest) => {
            stage.set(Stage::Application);
            application(&kept, manifest).await?
        }
        None => None,
    };
    let static_root = match inputs.zip(checks.manifest()) {
        Some((inputs, manifest)) => {
            stage.set(Stage::StaticBuild);
            Cow::Owned(inputs.build(&cx, &repo, manifest).await?)
        }
        None => Cow::Borrowed(project),
    };
    stage.set(Stage::Pulling);
    let mut again = Vec::new();
    if let Some(manifest) = checks.manifest() {
        // The Manifest's map is already in name order. Each name moves
        // into the report even after the Manifest has been consumed.
        for name in manifest.declared.keys() {
            let result = pull_again(project, name, &kept, &registry).await?;
            again.push((name.to_owned(), result));
        }
    }
    let mut checked = checks.finish(&static_root).await?;
    let preface = if checked.found.problems.is_empty() {
        String::new()
    } else {
        changed_preface(&again)
    };
    let Pulls { structures, pulled } = pulls(project, again, &mut checked.found);
    let check::Prepared { loaded, found } = checked.into_loaded(&preface, &WHO)?;
    let check::Loaded {
        manifest,
        built,
        tooling,
        files,
    } = loaded;
    let statics = match files {
        Some(files) => {
            stage.set(Stage::Static);
            if args.build_static == StaticSource::Build && files.folder.files.is_empty() {
                return Err(static_build::missing_output());
            }
            Some(hashed(files.not_found, files.folder, args.build_static).await?)
        }
        None => None,
    };

    stage.set(Stage::ReadingMigrations);
    let migrations = project_migrations(project, &WHO)?;
    let latest = existing.as_ref().and_then(|e| e.latest.as_ref());
    // Data-loss refusals come first, even for a divergent project.
    // Identify additions by name until we know the prefix is intact.
    if let Some(latest) = latest {
        if !args.allow_data_loss {
            loses_nothing(project, &migrations, latest)?;
        }
        check_continuity(latest, &migrations)?;
    }
    let applied = latest.map_or(0, Vec::len);
    let name = manifest_name(&manifest)?;

    stage.set(Stage::Git);
    let expected = match &existing {
        Some(found) => source::expected(&kept, &name, Some(found.id)).await?,
        None => source::Target::default(),
    };
    let packed = repo
        .upload(&kept, &name, &installation, &expected, &args.consent)
        .await?;
    // A new id is not known until creation. Reserve the longest positive
    // bigint and the exact wire size of the server's 32-digit receipt.
    body(
        &built.bundle,
        &manifest,
        Source::Hosted {
            commit: &git_commit,
            id: expected.id.unwrap_or(i64::MAX),
            receipt: "00000000000000000000000000000000",
        },
        &migrations,
        &structures,
        statics.as_ref(),
        &WHO,
    )?;
    Ok((
        Ready {
            kept,
            added: migrations
                .iter()
                .skip(applied)
                .map(|m| m.name.clone())
                .collect(),
            name,
            target: expected,
            manifest,
            migrations,
            bundle: built.bundle,
            existing,
            git_commit,
            structures,
            pulled,
            warnings: found.warnings,
            notes: found.notes,
            project: project.to_path_buf(),
            own: own.to_path_buf(),
            tooling,
            map: built.map,
            statics,
        },
        packed,
    ))
}

/// The files of the folder, each read once to its digest and size as it is
/// now (the installation checks the bytes it is sent against the digest).
async fn hashed(
    not_found: crate::static_site::NotFound,
    folder: super::static_folder::Folder,
    source: StaticSource,
) -> Result<Statics, Ending> {
    let super::static_folder::Folder {
        root,
        files: entries,
    } = folder;
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let size = entry.size;
        let hashed = super::static_folder::hash(&root, &entry.beneath, size)
            .await
            .map_err(|error| {
                Ending::new(
                    Exit::Failed,
                    "project-file",
                    format!(
                        "the static file {} changed after it was checked or cannot be read ({error}): make it readable by you, or restore it as it was checked, then run vibe deploy again",
                        Theirs::from(entry.path.as_str())
                    ),
                )
            })?;
        files.push(Carried {
            path: entry.path,
            beneath: entry.beneath,
            digest: hashed.digest,
            size,
        });
    }
    if source == StaticSource::Build {
        // A depth-first walk is not path order (e.g. a.js precedes a/b).
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    }
    let unique: Vec<usize> = {
        let mut seen = BTreeSet::new();
        files
            .iter()
            .enumerate()
            .filter_map(|(at, file)| seen.insert(file.digest.as_str()).then_some(at))
            .collect()
    };
    Ok(Statics {
        not_found,
        root,
        files,
        unique,
        source,
    })
}

fn inventory(files: &[Carried]) -> String {
    let mut hash = Sha256::new();
    for file in files {
        hash.update(file.path.as_bytes());
        hash.update(b"\0");
        hash.update(file.digest.as_str().as_bytes());
        hash.update(b"\n");
    }
    crate::hex::encode(&hash.finalize())
}

struct Pulls {
    structures: BTreeMap<String, Fingerprint>,
    pulled: Vec<PulledResource>,
}

/// Append pull findings after the shared checks. A warning can extend
/// one from the Resource check. Only databases have fingerprints.
fn pulls(project: &Path, again: Vec<(String, Again)>, found: &mut Found) -> Pulls {
    let mut structures = BTreeMap::new();
    let mut pulled = Vec::with_capacity(again.len());
    for (name, how) in again {
        let files = match how {
            Again::Pulled { fingerprint, files } => {
                if !files.is_empty() {
                    let paths = files.join(" and ");
                    let said = if fingerprint.is_some() {
                        format!(
                            "The structure of {name} changed since it was pulled: {paths} updated to it, and this Version was built against the new structure. Commit {paths}"
                        )
                    } else {
                        format!(
                            "{name} changed since it was pulled: {paths} updated to it, and this Version was built against it. Commit {paths}"
                        )
                    };
                    found.notes.push(
                        Notice::note(NoteReason::StructureUpdated, said)
                            .with("resource", &name)
                            .with("files", &files),
                    );
                }
                if let Some(fingerprint) = fingerprint {
                    // Both the Version and the pull report name the Resource.
                    structures.insert(name.clone(), fingerprint);
                }
                files
            }
            Again::NoGrant | Again::Unavailable => {
                let definition = match definition_fingerprint(project, &name) {
                    Some(fingerprint) => {
                        // The Version records the last known structure as well.
                        structures.insert(name.clone(), fingerprint);
                        Definition::Read
                    }
                    None => Definition::Unread,
                };
                let why = if matches!(how, Again::NoGrant) {
                    NotPulled::NoGrant
                } else {
                    NotPulled::Unavailable
                };
                not_pulled(&name, why, definition, found);
                Vec::new()
            }
            Again::StorageNotPulled { why } => {
                storage_not_pulled(&name, why, found);
                Vec::new()
            }
            Again::Left => Vec::new(),
        };
        pulled.push(PulledResource {
            changed: !files.is_empty(),
            files,
            resource: name,
        });
    }
    Pulls { structures, pulled }
}

/// The files updated by a pull must still be committed if a later check fails.
fn changed_preface(again: &[(String, Again)]) -> String {
    let mut databases = Vec::new();
    let mut storage = Vec::new();
    let mut files = Vec::new();
    for (name, how) in again {
        if let Again::Pulled {
            fingerprint,
            files: written,
        } = how
            && !written.is_empty()
        {
            if fingerprint.is_some() {
                databases.push(name.as_str());
            } else {
                storage.push(name.as_str());
            }
            files.extend(written.iter().map(String::as_str));
        }
    }
    if files.is_empty() {
        return String::new();
    }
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
pub(super) fn manifest_name(manifest: &Manifest) -> Result<ApplicationName, Ending> {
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
    let Some(found) = lookup(kept, name).await? else {
        return Ok(None);
    };
    let id = found.application_id.ok_or_else(source::unavailable)?;
    let application = found.application;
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
        id,
        application,
        latest,
    }))
}

pub(super) async fn lookup(
    kept: &Kept,
    name: &ApplicationName,
) -> Result<Option<IdentifiedApplication<'static>>, Ending> {
    let found: IdentifiedApplication<'static> = match call(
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
    let application = &found.application;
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
    if application.name.as_ref() != name.as_str() || !found.application_id.is_some_and(|id| id > 0)
    {
        return Err(source::unavailable());
    }
    Ok(Some(found))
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
async fn git(cx: &Cx<'_>, source: &Repository, args: &[&str]) -> Result<GitRan, Ending> {
    let ran = run_git(cx, source, args, KeptOutput::up_to(TEXT_BYTES)).await?;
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
    source: &Repository,
    args: &[&str],
    out: O,
) -> Result<super::child::Ran<O, KeptOutput>, Ending> {
    let args: Vec<_> = args.iter().copied().map(OsStr::new).collect();
    cx.git(source, &args, out, KeptOutput::up_to(TEXT_BYTES))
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
async fn committed(cx: &Cx<'_>, source: &Repository) -> Result<String, Ending> {
    let not_a_repository = |why: &str| {
        Ending::theirs(
            Exit::Failed,
            "not-a-repository",
            &format!(
                "the project is not in a Git repository with a commit ({why}): a deploy sends the commit the project is at. Make it one (git init, then commit everything), then run vibe deploy again"
            ),
        )
    };
    let found = git(cx, source, &["rev-parse", "--show-prefix"]).await?;
    if found.end == GitEnd::Failed {
        return Err(not_a_repository(&format!("git says: {}", found.words)));
    }
    let prefix = found
        .out
        .strip_suffix('\n')
        .unwrap_or(&found.out)
        .to_owned();
    let found = git(
        cx,
        source,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .await?;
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
        "--ignore-submodules=dirty",
        "--no-renames",
        "--",
        ".",
    ];
    let sink = Uncommitted {
        records: Lines::records_of_at_most(GIT_RECORD_BYTES),
        read: Named {
            prefix,
            first: BTreeSet::new(),
            count: 0,
        },
    };
    let ran = run_git(cx, source, &status, sink).await?;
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
    latest: &[Recorded],
) -> Result<(), Ending> {
    let applied: BTreeSet<&str> = latest.iter().map(|m| m.name.as_str()).collect();
    let meta = project.join("migrations").join("meta");
    let mut stopping = Vec::new();
    for migration in migrations
        .iter()
        .filter(|m| !applied.contains(m.name.as_str()))
    {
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
fn check_continuity(latest: &[Recorded], migrations: &[ProjectMigration]) -> Result<(), Ending> {
    let Some(difference) = first_difference(latest, migrations) else {
        return Ok(());
    };
    let why = match difference.reason {
        Mismatch::Missing => format!(
            "the Application's latest Version has the migration {}, which migrations/ does not have",
            difference.recorded
        ),
        Mismatch::Name(name) => format!(
            "the latest Version's migration number {} is {}, and the project's is {}",
            difference.position.saturating_add(1),
            difference.recorded,
            name
        ),
        Mismatch::Content => {
            format!(
                "the migration {} differs from the one the latest Version has (its text changed since it was deployed)",
                difference.recorded
            )
        }
    };
    Err(Ending::theirs(
        Exit::Failed,
        RefusalReason::MigrationsDiverged.word(),
        &format!(
            "The project's migrations do not continue the Application's latest Version's (its migrations are the ones applied, also after going back): {why}. Bring migrations/ in line with the repository's history (a deployed migration is never changed or removed; another Contributor's migrations may not be pulled into your copy yet: git pull), then run vibe deploy again; nothing was sent"
        ),
    ))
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

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Local(&'a str),
    Hosted {
        commit: &'a str,
        id: i64,
        receipt: &'a str,
    },
}

#[derive(Serialize)]
struct Submission<'a> {
    #[serde(flatten)]
    version: VersionBody<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hosted_receipt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    application_id: Option<i64>,
}

/// The Version's body, at most [`MAX_VERSION_BYTES`].
pub(super) fn body(
    bundle: &str,
    manifest: &Manifest,
    source: Source<'_>,
    migrations: &[ProjectMigration],
    structures: &BTreeMap<String, Fingerprint>,
    statics: Option<&Statics>,
    who: &Who,
) -> Result<Bytes, Ending> {
    // Use the same serializer for the preflight bound and the final body.
    let (git_commit, application_id, hosted_receipt) = match source {
        Source::Local(commit) => (commit, None, None),
        Source::Hosted {
            commit,
            id,
            receipt,
        } => (commit, Some(id), Some(receipt)),
    };
    let body = serde_json::to_vec(&Submission {
        application_id,
        hosted_receipt,
        version: VersionBody {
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
        },
    })
    .map_err(|_| tool_failed(who.command, "cannot write the Version as JSON", who))?;
    if body.len() > MAX_VERSION_BYTES {
        return Err(too_large(who));
    }
    Ok(Bytes::from(body))
}

/// The Application created: `POST /v1/applications`.
async fn create(
    ready: &Ready,
    progress: &Progress,
) -> Result<IdentifiedApplication<'static>, Ending> {
    let kept = &ready.kept;
    let body = serde_json::to_vec(&CreateApplicationBody {
        name: &ready.name,
        description: ready.manifest.description.as_deref(),
    })
    .map_err(|_| tool_failed("vibe deploy", "cannot write the Application as JSON", &WHO))?;
    // The callback runs after connection and handshake and before the
    // request is sent: an interruption, lost reply or malformed answer from
    // here on leaves the creation unknown, not confirmed.
    let response = client::observed(
        &kept.at(),
        Method::POST,
        &ApiPath::Applications.target(),
        Sign::Credential(&kept.credential),
        Some(Bytes::from(body)),
        client::ANSWER_TIMEOUT,
        || progress.creation.set(Creation::Unknown),
    )
    .await
    .map_err(|failure| super::failed(kept.at(), failure))?;
    let reply = response.reply;
    if reply.status == StatusCode::UNAUTHORIZED {
        progress.creation.set(Creation::Existing);
        return Err(sign_in_expired(kept));
    }
    if reply.status.is_client_error() {
        // A definite refusal proves this deploy did not create one.
        progress.creation.set(Creation::Existing);
        return Err(not_success(kept.at(), &reply));
    }
    if reply.status == StatusCode::CREATED {
        let Some(json) = reply.json else {
            return Err(super::unexpected(kept.at(), "its answer is not JSON"));
        };
        let made: IdentifiedApplication<'static> = shaped(kept.at(), json)?;
        if made.application.name.as_ref() != ready.name.as_str()
            || !made.application.contributor
            || !made.application_id.is_some_and(|id| id > 0)
        {
            return Err(super::unexpected(
                kept.at(),
                "its answer to the creation is not the Application asked for",
            ));
        }
        progress.creation.set(Creation::Created);
        return Ok(made);
    }
    if reply.status.is_server_error() {
        return Err(not_success(kept.at(), &reply));
    }
    Err(super::unexpected(
        kept.at(),
        &format!(
            "it answered {} where the API answers otherwise",
            reply.status
        ),
    ))
}

/// Whether `reply` is the API's refusal with this `reason`.
fn refusal_is(reply: &client::Reply, reason: RefusalReason) -> bool {
    refusal(reply).is_some_and(|refusal| refusal.is(reason))
}

/// What `POST .../versions` answers.
#[derive(Deserialize)]
struct SentVersion {
    number: u64,
    git_commit: String,
    source: crate::api::wire::VersionSource<'static>,
}

/// The Application created when there is none, then the Version sent.
async fn send(
    ready: &Ready,
    packed: source::Packed,
    progress: &Progress,
    recovery: &mut source::Recovery,
) -> Result<Done, Ending> {
    let kept = &ready.kept;
    let (application, created) = match &ready.existing {
        Some(_) => (None, Origin::Existing),
        None => (Some(create(ready, progress).await?), Origin::Created),
    };
    let id = match &application {
        Some(made) => {
            let id = made.application_id.ok_or_else(source::unavailable)?;
            // Cancellation during this check also leaves the current identity unknown.
            progress.creation.set(Creation::CreatedOffName);
            let target = source::expected(kept, &ready.name, Some(id)).await?;
            if target.id != Some(id) || target.destination.is_some() {
                return Err(source::unavailable());
            }
            progress.creation.set(Creation::Created);
            id
        }
        None => {
            let id = ready.target.id.ok_or_else(source::unavailable)?;
            if ready
                .existing
                .as_ref()
                .is_some_and(|existing| existing.id != id)
            {
                return Err(source::unavailable());
            }
            id
        }
    };
    let upload = packed.bind(id, &ready.target);
    let published = source::publish(kept, &ready.name, &upload, recovery).await?;
    let submission = body(
        &ready.bundle,
        &ready.manifest,
        Source::Hosted {
            commit: &ready.git_commit,
            id,
            receipt: &published.receipt,
        },
        &ready.migrations,
        &ready.structures,
        ready.statics.as_ref(),
        &WHO,
    )?;
    // The files before the Version: the installation is asked which it
    // lacks, and each of those is sent, one at a time.
    let sent_static = match &ready.statics {
        Some(statics) => Some(send_files(ready, id, statics).await?),
        None => None,
    };
    let application = match (&application, &ready.existing) {
        (Some(made), _) => &made.application,
        (None, Some(existing)) => &existing.application,
        (None, None) => return Err(tool_failed("vibe deploy", "has no Application", &WHO)),
    };
    let reply = client::observed(
        &kept.at(),
        Method::POST,
        &ApiPath::Versions(&ready.name).target(),
        Sign::Credential(&kept.credential),
        Some(submission),
        SEND_TIMEOUT,
        || {
            progress.version.set(VersionPhase::Attempted);
            if ready.target.destination.is_none() {
                *recovery = source::Recovery::HostedVersion;
            }
        },
    )
    .await
    .map_err(|failure| match failure {
        Failure::Unreachable(why) => {
            if progress.version.get() == VersionPhase::Attempted {
                progress.version.set(VersionPhase::Unknown);
                maybe_live(Unsure::Unreachable, &why)
            } else {
                super::failed(kept.at(), Failure::Unreachable(why))
            }
        }
        Failure::Unexpected(what) => {
            if progress.version.get() == VersionPhase::Attempted {
                progress.version.set(VersionPhase::Unknown);
                maybe_live(Unsure::Unreachable, &what)
            } else {
                super::failed(kept.at(), Failure::Unexpected(what))
            }
        }
        // The handshake failed, or the authorities could not be read:
        // nothing of the Version was sent.
        refused @ (Failure::Certificate(_) | Failure::CaFile(_)) => {
            super::failed(kept.at(), refused)
        }
    })?
    .reply;
    // A 4xx refusal establishes that no Version was recorded, so a hosted
    // push warning is no longer needed. A 5xx or unverified answer does not.
    if matches!(recovery, source::Recovery::HostedVersion) && reply.status.is_client_error() {
        *recovery = source::Recovery::None;
    }
    let serving = ready
        .existing
        .as_ref()
        .and_then(|existing| existing.application.serving_version);
    match reply.status {
        StatusCode::CREATED => (),
        StatusCode::UNAUTHORIZED => {
            progress.version.set(VersionPhase::DefiniteNotTaken);
            return Err(sign_in_expired(kept));
        }
        StatusCode::UNPROCESSABLE_ENTITY => {
            progress.version.set(VersionPhase::DefiniteNotTaken);
            if let Some(ending) = load_refused(ready, &reply).await {
                return Err(ending);
            }
            return Err(refused(kept, &reply, serving));
        }
        status if status.is_client_error() => {
            progress.version.set(VersionPhase::DefiniteNotTaken);
            return Err(refused(kept, &reply, serving));
        }
        _ => {
            progress.version.set(VersionPhase::Unknown);
            return Err(version_uncertain(refused(kept, &reply, serving)));
        }
    }
    let Some(sent) = reply
        .json
        .and_then(|body| body.to_object::<SentVersion>().ok())
        .filter(|sent| {
            sent.git_commit == ready.git_commit
                && match (&sent.source, &ready.target.destination) {
                    (
                        crate::api::wire::VersionSource::Hosted {
                            application_id,
                            receipt,
                        },
                        None,
                    ) => *application_id == id && receipt == &published.receipt,
                    (
                        crate::api::wire::VersionSource::External {
                            application_id,
                            receipt,
                            repository,
                            r#ref,
                        },
                        Some(destination),
                    ) => {
                        *application_id == id
                            && receipt == &published.receipt
                            && repository == &destination.repository
                            && *r#ref == crate::hosted_git::external::reference(&ready.git_commit)
                    }
                    _ => false,
                }
        })
    else {
        progress.version.set(VersionPhase::Unknown);
        return Err(version_uncertain(Ending::new(
            Exit::Failed,
            "unexpected",
            format!(
                "the installation answered the Version, but the tool could not verify its answer for Application {}",
                ready.name
            ),
        )));
    };
    *recovery = source::Recovery::None;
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
async fn send_files(ready: &Ready, id: i64, statics: &Statics) -> Result<StaticOutput, Ending> {
    let kept = &ready.kept;
    let asked: Vec<&Carried> = statics.unique_files().collect();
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
            &ApiPath::StaticMissingById {
                application: &ready.name,
                id,
            }
            .target(),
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
        let limit = file.size.saturating_add(1);
        let bytes = super::static_folder::read_again(&statics.root, &file.beneath, limit)
            .await
            .map_err(|error| {
                Ending::new(
                    Exit::Failed,
                    "project-file",
                    format!(
                        "the static file {} changed after it was checked and cannot be read as it was ({error}): restore it as it was checked, then run vibe deploy again",
                        Theirs::from(file.path.as_str())
                    ),
                )
            })?;
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size != file.size || crate::static_site::Digest::of(&bytes) != file.digest {
            return Err(Ending::new(
                Exit::Failed,
                "project-file",
                format!(
                    "the static file {} changed after it was checked (it is no longer the {} bytes with its checked SHA-256): restore it as it was checked, then run vibe deploy again",
                    Theirs::from(file.path.as_str()),
                    file.size
                ),
            ));
        }
        let reply = client::send_waiting(
            &kept.at(),
            Method::PUT,
            &ApiPath::StaticFileById {
                application: &ready.name,
                id,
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
        sha256: (statics.source == StaticSource::Build).then(|| inventory(&statics.files)),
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
        timeout: Some(super::load::MAPPING_TIMEOUT),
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
            Some(
                RefusalReason::MigrationTimedOut
                | RefusalReason::StaticRefused
                | RefusalReason::StaticFileMissing,
            ),
        ) => {
            // A failure of the Version itself. Keep the installation's explanation.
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
    let address = ready.kept.at().application_url(&application.address);
    let mut text = if disabled {
        // Never that it is served: it is not, until it is enabled.
        format!(
            "Deployed {} as Version {number}: a Platform administrator has disabled the Application, so {address} answers that it is disabled until a Platform administrator enables it",
            words(&ready.name)
        )
    } else {
        format!(
            "Deployed {}: it is live at {address} as Version {number}",
            words(&ready.name)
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
        if let Some(digest) = &statics.sha256 {
            text.push_str(&format!("Static inventory SHA-256: {digest}\n"));
        }
    }
    text.push_str(&visible_to_words(
        &ready.kept,
        &ready.name,
        &address,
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

    /// What the unified finalization says after this deploy created the
    /// Application: a definite refusal keeps the no-Version wording, while
    /// an unknown Version outcome says it may or may not have gone live and
    /// never claims the Application has no Version.
    #[test]
    fn a_created_application_that_stays_says_so_in_the_error() {
        for version in [
            super::VersionPhase::NotAttempted,
            super::VersionPhase::DefiniteNotTaken,
        ] {
            let ending = super::finish_created(
                super::Ending::new(
                    super::Exit::Failed,
                    "migration-failed",
                    "The migration failed".to_owned(),
                ),
                "app",
                super::Creation::Created,
                version,
            );
            let (_, done) = ending.printed();
            let wire = shown(&done);
            assert_eq!(wire["error"]["created"], json!(true));
            let message = wire["error"]["message"].as_str().unwrap_or_default();
            assert!(
                message.contains("has no Version")
                    && message.contains("nothing is at its address")
                    && message.contains("Version was not taken"),
                "expected the definite refusal to keep the no-Version wording, got {message:?}"
            );
            assert!(
                !message.contains("may or may not have gone live"),
                "definite refusal must not say the Version may have gone live: {message:?}"
            );
        }

        let ending = super::finish_created(
            super::version_uncertain(super::Ending::new(
                super::Exit::Failed,
                "unavailable",
                "the platform could not complete the request".to_owned(),
            )),
            "app",
            super::Creation::Created,
            super::VersionPhase::Unknown,
        );
        let (_, done) = ending.printed();
        let wire = shown(&done);
        assert_eq!(wire["error"]["created"], json!(true));
        let message = wire["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("may or may not have gone live")
                && message.contains("created the Application app")
                && message.contains("confirmed creation is recorded"),
            "expected the unknown Version outcome to say what is known, got {message:?}"
        );
        assert!(
            !message.contains("no Version")
                && !message.contains("nothing is at its address")
                && !message.contains("without a Version"),
            "unknown Version outcome must not claim the Application has no Version: {message:?}"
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
