//! `vibe check [--project <directory>] [--timeout <seconds>] [--json]`
//! (blackbox/CONTRACT.md, "Checking a project").
//!
//! [`Checks`] sequences the project checks for both commands. Deployment
//! checks Git before Node, then looks up the Application and refreshes
//! declared Resources after reading the Manifest. Only a deployment uses
//! the inspected files and loaded bundle. Each command owns its deadline.
//!
//! What is looked at first, in order: the command line (clap: `2`), the
//! project (`not-a-project`), the sign-in (the kept credential, then the
//! installation's list of Resources: `4`), `node` (`node-missing`) and the
//! packages (`not-installed`). Then the six checks, one after the other,
//! each reporting every problem it finds: `manifest` (the SDK's tooling),
//! `resources` (left out when the Manifest cannot be read), `migrations`
//! (`drizzle-kit generate` against a copy of `migrations/`, which the
//! check also reads itself: see [`drizzle`]) and `types`
//! (`tsc`, which also lists the files it loaded: a browser's library among
//! them is the note `browser-types`), then load and static files. Warnings and the other notes come
//! from the `resources` check.
//!
//! **Nothing in the project is made, changed or removed.** What the check
//! and its tools write goes in the check's own folder ([`Scratch`]):
//! private (mode `0700`), in `TMPDIR`, made before the first tool runs,
//! every tool's `TMPDIR`, and removed in every ending (passed, failed, out
//! of time, interrupted). `drizzle-kit` writes its journal even when it
//! writes no migration, so it is given a copy of `migrations/` there; `tsc`
//! runs with `--noEmit`, and with `--incremental --tsBuildInfoFile` into
//! the folder, so that a tsconfig's `incremental` or `composite` writes no
//! build information beside it.
//!
//! **Endings.** The whole check is held to `--timeout` (300 s without it),
//! and `SIGINT`, `SIGTERM` and `SIGHUP` end it (`interrupted`): their
//! handlers are in place before the first tool starts. Either way the
//! check's future is dropped, which stops every tool's process group
//! ([`super::child`]), and then the own folder is removed
//! ([`project_tools`]).
//!
//! **Bounds.** What is kept of each tool's output: [`TEXT_BYTES`] of each
//! pipe (the Manifest's JSON: [`MANIFEST_BYTES`]), past which the rest is
//! read and dropped; of `tsc`, the first [`MAX_TYPE_ERRORS`] errors, each
//! line to [`LINE_BYTES`], the rest counted. Of the project's files: the
//! first line of a generated file, the first [`MAX_PULLED`] folders of
//! `resources/`, and `migrations/` as [`drizzle`] bounds it (past which
//! the check ends with `project-file`). A tool's words in a message: as
//! [`Cx::words`] keeps them, without its stack and without the own
//! folder's path.
//!
//! **Blocking file operations.** The check's own reading and copying of
//! the project's files are blocking calls on the tool's one thread, and the
//! timeout does not cut them off: a file system that hangs (a network
//! mount gone) hangs the check. That is accepted here because these are a
//! small project's files on the Builder's own machine, read once each and
//! bounded as above; and moving them to `tokio::fs` would gain nothing,
//! since it runs them on blocking threads that the runtime still waits for
//! when the command ends. Everything that can run long (the tools, the
//! installation) is inside the timeout.
//!
//! Every message is written for a Coding agent to act on, and names the
//! fix. Messages hold text of the project's and of the installation's (a
//! file's name, a contact, a tool's words): with `--json` it is written as
//! JSON writes text; in words every message goes through [`Theirs`], which
//! escapes control characters (the tool's own words have none).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::child::{Kept, Lines, Sink};
use super::credential_file::Place;
use super::drizzle::{self, Outcome};
use super::project_tools::{
    Bounded, Cx, DEFAULT_TIMEOUT, Scratch, Signals, TEXT_BYTES, Who, ended, node_is_there,
    own_folder_failed, tool_failed,
};
use super::pull::INDEX_FIRST_LINE;
use super::theirs::Theirs;
use super::wire::{Declarations, NoteReason, Notice};
use super::{
    Done, Ending, Exit, Output, client, project_of, read_kept, resource_folder, resources_folder,
    shaped,
};
use crate::answer::{ErrorWords, NoExtras};
use crate::api::wire::{ResourceRead, ResourcesView, SOURCE, SOURCE_PROTOCOL};
use crate::api_path::ApiPath;
use crate::open::{Member, ObjectOnly, Open, lenient};
use crate::resources::{ResourceKind, ResourceName};
use crate::structure::FIRST_LINE as SCHEMA_FIRST_LINE;
use authz::AccessLevel;

/// `vibe check`.
#[derive(clap::Args)]
pub struct CheckArgs {
    /// The project to check; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the whole check may take, in seconds (1 to 3600; 300
    /// without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), Duration::from_secs))]
    pub timeout: Option<Duration>,
    #[command(flatten)]
    pub output: Output,
}

/// How the check's messages name it.
const WHO: Who = Who {
    command: "vibe check",
    the: "the check",
    folder: "vibe-check",
};

/// What is kept of the SDK's tooling's answer on the Manifest.
const MANIFEST_BYTES: usize = 1024 * 1024;

/// The type errors reported one by one; the rest are counted.
const MAX_TYPE_ERRORS: usize = 50;

/// What is kept of one line of `tsc`'s output, and of one error's message.
const LINE_BYTES: usize = 16 * 1024;

/// The folders of `resources/` looked at for pulled Resources.
const MAX_PULLED: usize = 1000;

/// The current preparation step in a timeout or interruption message.
#[derive(Clone, Copy)]
pub(super) enum Stage {
    SignIn,
    Git,
    Node,
    Packages,
    Manifest,
    Application,
    Pulling,
    Resources,
    Migrations,
    Types,
    Load,
    StaticBuild,
    Static,
    ReadingMigrations,
}

impl Stage {
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::SignIn => "asking the installation which Resources are registered",
            Self::Git => "asking git whether everything is committed",
            Self::Application => "asking the installation for the Application",
            Self::Pulling => "pulling the declared Resources' structures again",
            Self::ReadingMigrations => "reading the migrations of migrations/",
            Self::Node => "asking node its version",
            Self::Packages => "finding the project's packages",
            Self::Manifest => "the manifest check (the SDK's tooling reading manifest.ts)",
            Self::Resources => "the resources check",
            Self::Migrations => {
                "the migrations check (drizzle-kit generate loading src/db/schema.ts)"
            }
            Self::Types => "the types check (tsc on the project)",
            Self::Load => "the load check (building the project and loading its bundle)",
            Self::StaticBuild => "building static files from the selected commit",
            Self::Static => "the static check (reading the static folder)",
        }
    }
}

/// Node resolves packages from the real path. Give each tool absolute paths.
pub(super) fn project(path: Option<&Path>, who: &Who) -> Result<PathBuf, Ending> {
    let folder = project_of(path, who.command)?;
    fs::canonicalize(&folder).map_err(|error| {
        Ending::new(
            Exit::Failed,
            "project-file",
            format!(
                "the project's folder cannot be read ({error}): make it readable by you, then run {} again",
                who.command
            ),
        )
    })
}

pub(super) async fn check(args: &CheckArgs) -> Result<Done, Ending> {
    let project = project(args.project.as_deref(), &WHO)?;
    // In place before the first tool starts: from here on these signals end
    // the check (below), not the program, so what it started is stopped.
    let mut signals = Signals::listen(&WHO)?;
    let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let stage = Cell::new(Stage::SignIn);
    // When a signal comes or the time is up, the check's future is dropped
    // inside `within`: every tool's process group is stopped then. The own
    // folder outlives it and is removed after, when nothing writes in it.
    let ended = match signals
        .within(limit, checked(&project, &own.path, &stage))
        .await
    {
        Bounded::Ended(ended) => ended,
        Bounded::TimedOut => Err(Ending::new(
            Exit::Failed,
            "check-timed-out",
            format!(
                "the check did not end within {} s and was stopped, with everything it started; it was in {}. Look at what that runs (src/db/schema.ts and what it imports are run by drizzle-kit), or give more time with --timeout <seconds>, then run vibe check again",
                limit.as_secs(),
                stage.get().words()
            ),
        )),
        Bounded::Interrupted(signal) => Err(interrupted(signal, stage.get())),
    };
    drop(own);
    ended
}

fn interrupted(signal: &str, stage: Stage) -> Ending {
    Ending::new(
        Exit::Failed,
        "interrupted",
        format!(
            "the check was interrupted ({signal}) in {}, and stopped everything it had started; nothing was decided: run vibe check again",
            stage.words()
        ),
    )
}

/// The registered Resources as the check reads them from `GET /v1/resources`:
/// the API's own type. Their texts are only ever put in a message or in
/// JSON (see the module's comment).
#[derive(Deserialize)]
#[serde(transparent)]
pub(super) struct Registry {
    resources: ResourcesView<'static>,
}

impl Registry {
    /// The Builder's Access level on the registered Resource `name`: `None`
    /// for one not registered, `Some(None)` for no Grant.
    pub(super) fn access_of(&self, name: &str) -> Option<Option<&'static str>> {
        self.resources
            .resources
            .iter()
            .find(|r| r.face.name == name)
            .map(|r| r.your_access.map(AccessLevel::word))
    }

    /// The kind the Resource `name` is registered with: `None` for one not
    /// registered.
    pub(super) fn kind_of(&self, name: &str) -> Option<ResourceKind> {
        self.resources
            .resources
            .iter()
            .find(|r| r.face.name == name)
            .map(|r| r.face.kind)
    }
}

/// The sign-in and the registry it read, before any project tools run.
pub(super) struct SignedIn {
    pub kept: super::credential_file::Kept,
    pub registry: Registry,
    pub source_installation: Option<String>,
}

pub(super) async fn signed_in() -> Result<SignedIn, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    let client::WithHeaders { reply, headers } = client::with_headers(
        &kept.at(),
        hyper::Method::GET,
        &ApiPath::Resources.target(),
        client::Sign::Credential(&kept.credential),
        None,
        client::ANSWER_TIMEOUT,
    )
    .await
    .map_err(|f| super::failed(kept.at(), f))?;
    let json = super::accepted_reply(&kept, reply, &[hyper::StatusCode::OK])?
        .map_err(|reply| super::not_success(kept.at(), &reply))?;
    let registry = shaped(kept.at(), json)?;
    Ok(SignedIn {
        kept,
        registry,
        source_installation: super::capabilities::single(
            &headers,
            crate::api::wire::SOURCE_INSTALLATION,
        )
        .filter(|id| {
            super::capabilities::single(&headers, SOURCE) == Some(SOURCE_PROTOCOL)
                && id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .map(str::to_owned),
    })
}

/// The project's packages, as Node resolves them.
pub(super) struct Packages {
    pub tooling: PathBuf,
    sdk_version: String,
    tsc: PathBuf,
    drizzle_kit: PathBuf,
    /// Whether the project's SDK has the declarations of the globals
    /// (`globals.d.ts` beside its `tooling/`).
    declarations: Declarations,
    /// Whether the project's SDK maps a bundle's places to the project's.
    pub places: Places,
}

/// Whether a project's SDK maps the places of a refused load to the
/// project's (blackbox/CONTRACT.md, "A Version is made only of a bundle that
/// loads: The SDK"): seen once from its files, `tooling/positions.js` beside
/// the tooling. An SDK from before that ticket refuses `bundle --map` and has
/// no `positions`, so it is asked for neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Places {
    /// It makes a source map with the bundle and maps places through it.
    InProject,
    /// It is from before that: the bundle's places only.
    BundleOnly,
}

/// What the project checks found.
#[derive(Default)]
pub(super) struct Found {
    pub problems: Vec<Notice>,
    pub warnings: Vec<Notice>,
    pub notes: Vec<Notice>,
}

/// The Manifest as the SDK's tooling reads it.
pub(super) struct Manifest {
    /// The Application's name, as the tooling took it.
    pub name: String,
    pub description: Option<String>,
    /// The Resources it declares, by name, with the Access level of each.
    pub declared: BTreeMap<String, String>,
    /// The kind each declared Resource is declared with, by name
    /// (`postgres` or `storage`).
    pub kinds: BTreeMap<String, String>,
    /// `{ "resources": { ... } }`, as the tooling answered it.
    pub declared_access: Open,
    /// The `static` member of the Manifest, when it has one.
    pub static_files: Option<StaticManifest>,
}

/// The Manifest's `static`, as the SDK's tooling answered it: the folder (as
/// written, a trailing `/` dropped) and what a path no file answers does.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct StaticManifest {
    pub directory: String,
    pub not_found: crate::static_site::NotFound,
}

async fn checked(project: &Path, own: &Path, stage: &Cell<Stage>) -> Result<Done, Ending> {
    let signed = signed_in().await?;
    let cx = Cx::new(project, own, &WHO);
    let mut checks = Checks::begin(&cx, &WHO, stage, &signed.registry).await?;
    checks.note_sdk();
    report(checks.finish(project).await?.found, "")
}

/// A project with its packages located and the Manifest check complete.
/// Deployment can inspect the Manifest before the Resource check.
pub(super) struct Checks<'a> {
    cx: &'a Cx<'a>,
    who: &'a Who,
    stage: &'a Cell<Stage>,
    registry: &'a Registry,
    packages: Packages,
    manifest: Option<Manifest>,
    found: Found,
}

pub(super) struct Checked {
    pub found: Found,
    loaded: Option<Loaded>,
}

/// Available only after all six checks pass. Deployment still checks
/// static file hashes, data loss and migration continuity before sending.
pub(super) struct Loaded {
    pub manifest: Manifest,
    pub built: super::load::Built,
    pub tooling: PathBuf,
    pub files: Option<CheckedFolder>,
}

pub(super) struct CheckedFolder {
    pub not_found: crate::static_site::NotFound,
    pub folder: super::static_folder::Folder,
}

pub(super) struct Prepared {
    pub loaded: Loaded,
    pub found: Found,
}

impl Checked {
    pub(super) fn into_loaded(self, preface: &str, who: &Who) -> Result<Prepared, Ending> {
        match self.loaded {
            Some(loaded) => Ok(Prepared {
                loaded,
                found: self.found,
            }),
            None => Err(match report(self.found, preface) {
                Err(ending) => ending,
                Ok(_) => tool_failed(who.command, "built no bundle and found no problem", who),
            }),
        }
    }
}

impl<'a> Checks<'a> {
    pub(super) async fn begin(
        cx: &'a Cx<'a>,
        who: &'a Who,
        stage: &'a Cell<Stage>,
        registry: &'a Registry,
    ) -> Result<Self, Ending> {
        stage.set(Stage::Node);
        node_is_there(cx, who).await?;
        stage.set(Stage::Packages);
        let packages = packages(cx.project, who)?;
        let mut found = Found::default();
        stage.set(Stage::Manifest);
        let manifest = manifest(cx, &packages, &mut found, who).await?;
        Ok(Self {
            cx,
            who,
            stage,
            registry,
            packages,
            manifest,
            found,
        })
    }

    pub(super) fn manifest(&self) -> Option<&Manifest> {
        self.manifest.as_ref()
    }

    fn note_sdk(&mut self) {
        if let Some(warning) = super::sdk::version_warning(&self.packages.sdk_version) {
            self.found
                .notes
                .push(Notice::note(NoteReason::SdkVersion, warning));
        }
    }

    pub(super) async fn finish(self, static_root: &Path) -> Result<Checked, Ending> {
        let Self {
            cx,
            who,
            stage,
            registry,
            packages,
            manifest,
            mut found,
        } = self;
        if let Some(manifest) = &manifest {
            stage.set(Stage::Resources);
            resources(
                cx.project,
                &manifest.declared,
                &manifest.kinds,
                registry,
                &mut found,
            );
        }
        stage.set(Stage::Migrations);
        migrations(cx, &packages, &mut found, who).await?;
        stage.set(Stage::Types);
        types(cx, &packages, &mut found, who).await?;
        let Some(manifest) = manifest else {
            return Ok(Checked {
                found,
                loaded: None,
            });
        };
        stage.set(Stage::Load);
        let built = super::load::check(cx, &packages, &manifest, &mut found, who).await?;
        // A build problem does not hide a separate static file problem.
        stage.set(Stage::Static);
        let files = statics(static_root, &manifest, &mut found);
        let loaded = built
            .filter(|_| found.problems.is_empty())
            .map(|built| Loaded {
                manifest,
                built,
                tooling: packages.tooling,
                files,
            });
        Ok(Checked { found, loaded })
    }
}

/// The sixth check, `static`: the Manifest's folder read, what is refused of
/// it a problem. Made only when the Manifest has `static`. The files read
/// are returned, for a deploy to hash and send.
fn statics(project: &Path, manifest: &Manifest, found: &mut Found) -> Option<CheckedFolder> {
    let wanted = manifest.static_files.as_ref()?;
    match super::static_folder::read(project, &wanted.directory) {
        Ok(folder) => Some(CheckedFolder {
            not_found: wanted.not_found,
            folder,
        }),
        Err(problems) => {
            found.problems.extend(
                problems
                    .iter()
                    .map(|problem| problem.notice(&wanted.directory)),
            );
            None
        }
    }
}

/// `message` as words: the tool's own, with the project's and the
/// installation's text in it escaped.
fn words(message: &str) -> String {
    Theirs::from(message).to_string()
}

fn message_of(item: &Notice) -> &str {
    &item.message
}

/// The check's report: `Ok` when there is no problem, else the ending
/// `check-failed`, whose message begins with `preface` (empty, or a
/// sentence of the command's own and a space).
pub(super) fn report(found: Found, preface: &str) -> Result<Done, Ending> {
    let Found {
        problems,
        warnings,
        notes,
    } = found;
    let mut text = String::new();
    let count = problems.len();
    if count == 0 {
        text.push_str("The check passed: no problem.\n");
    } else {
        let s = if count == 1 { "" } else { "s" };
        text.push_str(&format!("The check failed: {count} problem{s}.\n"));
    }
    for (title, items, with_check) in [
        ("Problems", &problems, true),
        ("Warnings", &warnings, false),
        ("Notes", &notes, false),
    ] {
        if items.is_empty() {
            continue;
        }
        text.push_str(&format!("{title}:\n"));
        for item in items {
            let reason = item.reason.as_str();
            match item.check.as_deref().filter(|_| with_check) {
                Some(check) => text.push_str(&format!(
                    "  - [{check}] {reason}: {}\n",
                    words(message_of(item))
                )),
                None => text.push_str(&format!("  - {reason}: {}\n", words(message_of(item)))),
            }
            // Escaped where it was made.
            for line in item.said.iter().flat_map(|said| said.lines()) {
                text.push_str(&format!("    {line}\n"));
            }
        }
    }
    let Some(first) = problems.first() else {
        return Ok(Done::of(
            &CheckBody {
                ok: true,
                problems: &problems,
                warnings: &warnings,
                notes: &notes,
                error: None,
            },
            text,
        )?);
    };
    let s = if count == 1 { "" } else { "s" };
    let message = format!(
        "{preface}the check found {count} problem{s}; the first: {}",
        message_of(first)
    );
    if !preface.is_empty() {
        text = format!("{}\n{text}", words(preface.trim_end()));
    }
    let report = Done::of(
        &CheckBody {
            ok: false,
            problems: &problems,
            warnings: &warnings,
            notes: &notes,
            error: Some(ErrorWords {
                reason: "check-failed".to_owned(),
                // Copied once: the ending below holds the same words, and a
                // check ends once per command.
                message: message.clone(),
                extras: NoExtras {},
            }),
        },
        text,
    )?;
    Err(Ending::check_failed(&message, report))
}

/// What `vibe check --json` prints: whether it passed, what it found, and,
/// when it did not pass, the error that ends the command.
#[derive(Serialize)]
struct CheckBody<'a, P> {
    ok: bool,
    problems: &'a [P],
    warnings: &'a [P],
    notes: &'a [P],
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ErrorWords>,
}

pub(super) fn packages(project: &Path, who: &Who) -> Result<Packages, Ending> {
    let sdk = super::project_tools::sdk_dir(project, who)?;
    let sdk_version = super::sdk::compatible_version(&sdk)?;
    let tooling = sdk.join("tooling/main.js");
    let has_globals = sdk.join("globals.d.ts").is_file();
    let places = if tooling.with_file_name("positions.js").is_file() {
        Places::InProject
    } else {
        Places::BundleOnly
    };
    Ok(Packages {
        sdk_version,
        declarations: if has_globals {
            Declarations::InSdk
        } else {
            Declarations::NotInSdk
        },
        places,
        tooling,
        tsc: super::project_tools::tsc(project, who)?,
        drizzle_kit: super::project_tools::drizzle_kit(project, who)?,
    })
}

/// The `manifest` check: the Manifest as the tooling reads it; none when it
/// cannot be read (and then a problem is in `found`). `who` names the
/// command in its endings.
pub(super) async fn manifest(
    cx: &Cx<'_>,
    packages: &Packages,
    found: &mut Found,
    who: &Who,
) -> Result<Option<Manifest>, Ending> {
    let ran = cx
        .run(
            &[
                packages.tooling.as_os_str(),
                OsStr::new("manifest"),
                cx.project.as_os_str(),
            ],
            Kept::up_to(MANIFEST_BYTES),
            Kept::up_to(TEXT_BYTES),
        )
        .await
        .map_err(|error| tool_failed("node", &format!("cannot be started ({error})"), who))?;
    // What the tooling answers (the SDK's own protocol): read as far as the
    // tool uses it, and no stricter.
    let answer: Option<ManifestAnswer> = if ran.out.over {
        None
    } else {
        Open::read(ran.out.bytes())
            .ok()
            .map(|open| open.to_object::<ManifestAnswer>().unwrap_or_default())
    };
    match (ran.status.code(), answer) {
        (Some(0), Some(answer)) => {
            let mut declared = BTreeMap::new();
            let mut kinds = BTreeMap::new();
            let read = answer
                .declared_access
                .as_ref()
                .and_then(|open| open.to::<ObjectOnly<DeclaredResources>>().ok())
                .map(|only| only.0)
                .unwrap_or_default();
            for (name, resource) in read.resources {
                declared.insert(name.clone(), resource.access);
                kinds.insert(name, resource.kind);
            }
            let declared_access = match answer.declared_access {
                Some(open) => open,
                None => Open::from_typed(&crate::registry::DeclaredAccess::default())?,
            };
            Ok(Some(Manifest {
                name: answer.name,
                description: answer.description,
                declared,
                kinds,
                declared_access,
                static_files: answer.static_files,
            }))
        }
        (
            Some(2),
            Some(ManifestAnswer {
                error: Some(error), ..
            }),
        ) => {
            let reason = error
                .reason
                .unwrap_or_else(|| "manifest-invalid".to_owned());
            let (line, column) = (error.line, error.column);
            let place = match (line, column) {
                (Some(line), Some(column)) => format!("manifest.ts, line {line}, column {column}"),
                (Some(line), None) => format!("manifest.ts, line {line}"),
                _ => "manifest.ts".to_owned(),
            };
            let message = format!(
                "{place}: {} Correct manifest.ts, then run vibe check again.",
                error.message
            );
            found.problems.push(
                Notice::new(&reason, message)
                    .found_by("manifest")
                    .with("file", &error.file)
                    .with("line", &line)
                    .with("column", &column),
            );
            Ok(None)
        }
        _ => Err(tool_failed(
            "the SDK's tooling (manifest)",
            &format!(
                "{} without an answer it understands ({})",
                ended(ran.status),
                cx.words(&ran.err.text(), "")
            ),
            who,
        )),
    }
}

/// What the SDK's tooling answers to `manifest`: the Manifest, or, when it
/// ended with `2`, the `error` it found in it. A member that is not what it
/// should be is as if it were not there.
#[derive(Default, Deserialize)]
struct ManifestAnswer {
    #[serde(default, deserialize_with = "lenient")]
    name: String,
    #[serde(default, deserialize_with = "lenient")]
    description: Option<String>,
    /// The `declared_access` as it came; none when it was not there.
    #[serde(default)]
    declared_access: Option<Open>,
    /// The Manifest's `static`: one that is not what it should be is as if
    /// it were not there.
    #[serde(default, rename = "static", deserialize_with = "lenient")]
    static_files: Option<StaticManifest>,
    #[serde(default, deserialize_with = "lenient_error")]
    error: Option<ManifestError>,
}

/// The Resources of a `declared_access`, each with its access and kind.
#[derive(Default, Deserialize)]
struct DeclaredResources {
    #[serde(default, deserialize_with = "lenient_resources")]
    resources: BTreeMap<String, DeclaredResource>,
}

/// One Resource of a `declared_access`: a member that is not text is `read`
/// and `postgres`.
#[derive(Deserialize)]
#[serde(from = "DeclaredRead")]
struct DeclaredResource {
    access: String,
    kind: String,
}

/// The members of a Resource of a `declared_access` that are read; one that
/// is not text is as missing.
#[derive(Default, Deserialize)]
struct DeclaredMembers {
    #[serde(default)]
    access: Member<String>,
    #[serde(default)]
    kind: Member<String>,
}

/// What a Resource is read as before it is a [`DeclaredResource`].
type DeclaredRead = Member<ObjectOnly<DeclaredMembers>>;

impl From<DeclaredRead> for DeclaredResource {
    fn from(read: DeclaredRead) -> Self {
        let members = read.into_is().map(|only| only.0).unwrap_or_default();
        Self {
            access: members
                .access
                .into_is()
                .unwrap_or_else(|| "read".to_owned()),
            kind: members
                .kind
                .into_is()
                .unwrap_or_else(|| "postgres".to_owned()),
        }
    }
}

/// `resources`, when it is an object of Resources; none when it is not.
fn lenient_resources<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, DeclaredResource>, D::Error> {
    Ok(Open::deserialize(deserializer)?
        .to::<BTreeMap<String, DeclaredResource>>()
        .unwrap_or_default())
}

/// The `error` of an answer: only an object is one.
fn lenient_error<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ManifestError>, D::Error> {
    Ok(Open::deserialize(deserializer)?
        .to::<ObjectOnly<ManifestError>>()
        .ok()
        .map(|only| only.0))
}

/// The `error` the tooling found in the Manifest.
#[derive(Default, Deserialize)]
struct ManifestError {
    #[serde(default, deserialize_with = "lenient")]
    reason: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    message: String,
    #[serde(default, deserialize_with = "lenient")]
    line: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    column: Option<u64>,
    #[serde(default)]
    file: Open,
}

/// How the first line of a file stands.
enum FirstLine {
    Missing,
    Generated,
    Other,
    Unreadable(io::Error),
}

/// Whether the declared database Resource `name` is pulled: both its files
/// there, each beginning with the first line `vibe pull` gives it.
pub(super) fn is_pulled(project: &Path, name: &str) -> bool {
    let folder = resource_folder(project, name);
    matches!(
        first_line(&folder.join("schema.ts"), SCHEMA_FIRST_LINE),
        FirstLine::Generated
    ) && matches!(
        first_line(&folder.join("index.ts"), INDEX_FIRST_LINE),
        FirstLine::Generated
    )
}

/// Whether the declared Storage Resource `name` is pulled:
/// `resources/<name>/storage.json` there, holding the `generated` the tool
/// writes (blackbox/CONTRACT.md, "Pulling a Storage Resource, checking and
/// deploying").
pub(super) fn is_storage_pulled(project: &Path, name: &str) -> bool {
    matches!(storage_file_state(project, name), FirstLine::Generated)
}

/// How the `storage.json` of `resources/<name>` stands: only a file the
/// tool wrote, small enough to be one, holds its `generated`. A link is not
/// one, and is never followed (blackbox/CONTRACT.md, "Storage: The local
/// loop": "a linked `storage.json` is not a pulled one").
fn storage_file_state(project: &Path, name: &str) -> FirstLine {
    let path = resource_folder(project, name).join("storage.json");
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => return FirstLine::Other,
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return FirstLine::Other,
        Err(error) if error.kind() == ErrorKind::NotFound => return FirstLine::Missing,
        Err(error) => return FirstLine::Unreadable(error),
    }
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return FirstLine::Missing,
        Err(error) => return FirstLine::Unreadable(error),
    };
    // The opened file's own type: a link swapped in between is not read.
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return FirstLine::Other,
        Err(error) => return FirstLine::Unreadable(error),
    }
    let mut bytes = Vec::new();
    if let Err(error) = file
        .take(super::pull::STORAGE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return FirstLine::Unreadable(error);
    }
    if u64::try_from(bytes.len()).is_ok_and(|n| n <= super::pull::STORAGE_FILE_BYTES)
        && super::pull::storage_generated(&bytes)
    {
        FirstLine::Generated
    } else {
        FirstLine::Other
    }
}

fn first_line(path: &Path, line: &str) -> FirstLine {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return FirstLine::Missing,
        Err(error) => return FirstLine::Unreadable(error),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return FirstLine::Other,
        Err(error) => return FirstLine::Unreadable(error),
    }
    let wanted = line.len().saturating_add(1);
    let mut bytes = Vec::with_capacity(wanted);
    if let Err(error) = file
        .take(u64::try_from(wanted).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
    {
        return FirstLine::Unreadable(error);
    }
    let begins = bytes
        .strip_prefix(line.as_bytes())
        .is_some_and(|rest| rest.is_empty() || rest == b"\n" || rest == b"\r");
    if begins {
        FirstLine::Generated
    } else {
        FirstLine::Other
    }
}

/// The `resources` check, its warnings, and its notes.
fn resources(
    project: &Path,
    declared: &BTreeMap<String, String>,
    kinds: &BTreeMap<String, String>,
    registry: &Registry,
    found: &mut Found,
) {
    let registered: BTreeMap<&str, &ResourceRead<'static>> = registry
        .resources
        .resources
        .iter()
        .map(|r| (r.face.name.as_ref(), r))
        .collect();
    for (name, access) in declared {
        let kind = kinds.get(name).map_or("postgres", String::as_str);
        let Some(resource) = registered.get(name.as_str()) else {
            let names: Vec<&str> = registered.keys().copied().collect();
            let those = if names.is_empty() {
                "no Resource is registered on this installation".to_owned()
            } else {
                format!("the Resources registered are: {}", names.join(", "))
            };
            found.problems.push(
                Notice::new(
                    "resource-not-registered",
                    format!("manifest.ts declares the Resource {name}, and no Resource of that name is registered on the installation ({those}): correct the name in manifest.ts, or ask a Platform administrator to register it, then run vibe check again"),
                )
                .found_by("resources")
                .with("resource", name),
            );
            continue;
        };
        // The kind the Manifest declares must be the kind the installation
        // registered (blackbox/CONTRACT.md, "Pulling a Storage Resource,
        // checking and deploying"): one problem is enough, as for a
        // Resource nothing of is registered.
        if ResourceKind::of(kind) != Some(resource.face.kind) {
            found.problems.push(
                Notice::new(
                    "resource-kind-mismatch",
                    format!("manifest.ts declares {name} with kind `{kind}`, and the Resource {name} registered on the installation is of kind `{}`: correct `kind` in manifest.ts, or choose another Resource, then run vibe check again", resource.face.kind.word()),
                )
                .found_by("resources")
                .with("resource", name)
                .with("declared_kind", &kind)
                .with("registered_kind", &resource.face.kind.word()),
            );
            continue;
        }
        if ResourceName::check(name).is_ok() {
            pulled(project, name, resource.face.kind, found);
        }
        // `None` is below every level, and a level is ordered by
        // `AccessLevel`'s `Ord` (structure, read, write); a declared word that
        // is no level is never above what is held.
        let held = resource.your_access;
        if held < AccessLevel::of(access.as_str()) {
            let holding = match held {
                Some(level) => format!("you hold {name} at {} only", level.word()),
                None => format!("you hold no Grant on {name}"),
            };
            found.warnings.push(
                Notice::new(
                    "own-grant-below-declared",
                    format!("manifest.ts declares {name} at {access}, and {holding}: the Application will refuse its operations on {name} at {access} to you, and to every User whose Groups hold no Grant at {access} or above. To use it yourself, ask {} for a Grant at {access}; tell the Builder who will be refused", resource.face.contact),
                )
                .with("resource", name)
                .with("declared", access)
                .with("held", &held)
                .with("contact", &resource.face.contact),
            );
        }
    }

    // Pulled and not declared.
    let Ok(listing) = fs::read_dir(resources_folder(project)) else {
        return;
    };
    let mut names = BTreeSet::new();
    for entry in listing.flatten().take(MAX_PULLED) {
        if let Ok(name) = entry.file_name().into_string() {
            names.insert(name);
        }
    }
    for name in names {
        if declared.contains_key(&name) {
            continue;
        }
        let schema = resource_folder(project, &name).join("schema.ts");
        let pulled_database =
            matches!(first_line(&schema, SCHEMA_FIRST_LINE), FirstLine::Generated);
        if pulled_database || matches!(storage_file_state(project, &name), FirstLine::Generated) {
            found.notes.push(
                Notice::note(
                    NoteReason::PulledNotDeclared,
                    format!("resources/{name}/ holds a pulled Resource that manifest.ts does not declare: declare {name} in manifest.ts if the Application uses it, or remove the folder resources/{name}/"),
                )
                .with("resource", &name),
            );
        }
    }
}

/// That the declared Resource `name`, of `kind`, is pulled: a database's
/// two files and a Storage Resource's `storage.json`, each written by
/// `vibe pull`.
fn pulled(project: &Path, name: &str, kind: ResourceKind, found: &mut Found) {
    let mut wrong = Vec::new();
    let mut by_hand = false;
    if kind == ResourceKind::Storage {
        let shown = format!("resources/{name}/storage.json");
        match storage_file_state(project, name) {
            FirstLine::Generated => {}
            FirstLine::Missing => wrong.push(format!("{shown} is not there")),
            FirstLine::Other => {
                by_hand = true;
                wrong.push(format!(
                    "{shown} was not written by vibe pull (it does not hold \"generated\": \"{}\")",
                    super::pull::STORAGE_GENERATED
                ));
            }
            FirstLine::Unreadable(error) => {
                wrong.push(format!("{shown} cannot be read ({error})"));
            }
        }
    } else {
        for (file, line) in [
            ("schema.ts", SCHEMA_FIRST_LINE),
            ("index.ts", INDEX_FIRST_LINE),
        ] {
            let shown = format!("resources/{name}/{file}");
            match first_line(&resource_folder(project, name).join(file), line) {
                FirstLine::Generated => {}
                FirstLine::Missing => wrong.push(format!("{shown} is not there")),
                FirstLine::Other => {
                    by_hand = true;
                    wrong.push(format!(
                        "{shown} was not written by vibe pull (it does not begin with `{line}`)"
                    ));
                }
                FirstLine::Unreadable(error) => {
                    wrong.push(format!("{shown} cannot be read ({error})"));
                }
            }
        }
    }
    if wrong.is_empty() {
        return;
    }
    let fix = if by_hand {
        format!(
            "move the file that vibe pull did not write away first, then run `vibe pull {name}`"
        )
    } else {
        format!("run `vibe pull {name}`")
    };
    found.problems.push(
        Notice::new(
            "resource-not-pulled",
            format!("manifest.ts declares {name}, and it is not pulled: {}. To pull it, {fix}, then run vibe check again", wrong.join("; ")),
        )
        .found_by("resources")
        .with("resource", name),
    );
}
/// The `migrations` check: `drizzle-kit generate` against a copy of
/// `migrations/` in the check's own folder, and the copy read by the check
/// itself ([`drizzle::generate`], which says how it is decided).
/// Its problems are worded as the check's, whichever command runs it; `who`
/// names the command in its endings.
async fn migrations(
    cx: &Cx<'_>,
    packages: &Packages,
    found: &mut Found,
    who: &Who,
) -> Result<(), Ending> {
    drizzle::copy_migrations(cx, who)?;
    let outcome = drizzle::generate(cx, &packages.drizzle_kit, &[], who).await?;
    let behind = |message: &str| Notice::new("migrations-behind", message).found_by("migrations");
    match outcome {
        Outcome::Unreadable { what, stray } => found.problems.push(
            Notice::new(
                "migrations-unreadable",
                drizzle::unreadable_message(&what, stray, &WHO),
            )
            .found_by("migrations"),
        ),
        Outcome::Written(_) => found.problems.push(behind(
            "src/db/schema.ts changed since the last migration in migrations/: generating migrations now would write one. Generate it with `vibe generate`, which writes it into migrations/ and stops before one that destroys data (then ask the Builder, as it says), read the SQL it wrote, then run vibe check again",
        )),
        Outcome::InStep => {}
        Outcome::Asked => found.problems.push(behind(
            "src/db/schema.ts changed since the last migration in migrations/, and drizzle-kit has a question about the change (a table or column renamed, or removed and made anew?) that it cannot ask without a terminal, so `vibe generate` writes nothing for it: make the change in steps, each followed by `vibe generate` (add the new column or table, keeping the old one; copy the values in an empty migration made with `vibe generate --empty`; then remove the old one), then run vibe check again",
        )),
        Outcome::SchemaFailed(how) => found.problems.push(
            Notice::new("own-schema-failed", drizzle::schema_failed(&how, &WHO))
                .found_by("migrations"),
        ),
    }
    Ok(())
}
/// One error `tsc` gave.
struct TypeError {
    file: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
    message: String,
}

/// `tsc --pretty false --listFiles`'s output, read as it streams: the
/// errors, the first [`MAX_TYPE_ERRORS`] kept and the rest counted, and of
/// the files listed after them only the names of a browser's library files.
///
/// A line is told by its form: a diagnostic is `file(line,col): error TSn:
/// ...` or `error TSn: ...` ([`type_error`]), its continuation begins with a
/// space, and a line of the listing is one absolute path with nothing else
/// (`--pretty false` writes no colour and no summary). A diagnostic's line
/// is never an absolute path alone, and a path alone is never read as an
/// error.
struct TypeErrors {
    lines: Lines,
    read: ReadErrors,
}

/// What [`TypeErrors`] has read so far.
struct ReadErrors {
    kept: Vec<TypeError>,
    more: usize,
    /// Whether the last error seen is the last one kept, so that a line of
    /// its message's continuation is added to it.
    last_kept: bool,
    /// What else was printed, for when nothing could be read as an error
    /// (the listing's lines are not kept there).
    other: Kept,
    /// The browser's library files among those listed, by name, at most
    /// [`MAX_BROWSER_FILES`]: past it a name is not kept (one is enough for
    /// the note, and TypeScript has fewer than that).
    browser: BTreeSet<String>,
}

/// The most names of a browser's library files kept from `--listFiles`.
const MAX_BROWSER_FILES: usize = 16;

/// The name of `line`, a line of `tsc --listFiles`, when it is a library
/// file of a browser: `lib.dom*.d.ts` or `lib.webworker*.d.ts` in
/// TypeScript's own `lib/` folder (`.../typescript/lib/`).
fn browser_library(line: &str) -> Option<&str> {
    let path = Path::new(line);
    let folder = path.parent()?;
    if folder.file_name()? != "lib" || folder.parent()?.file_name()? != "typescript" {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let browser = (name.starts_with("lib.dom") || name.starts_with("lib.webworker"))
        && name.ends_with(".d.ts");
    browser.then_some(name)
}

impl TypeErrors {
    fn new() -> Self {
        Self {
            lines: Lines::of_at_most(LINE_BYTES),
            read: ReadErrors {
                kept: Vec::new(),
                more: 0,
                last_kept: false,
                other: Kept::up_to(TEXT_BYTES),
                browser: BTreeSet::new(),
            },
        }
    }
}

/// A line of `tsc --pretty false`: `file(line,col): error TSnnnn: message`,
/// or `error TSnnnn: message` with no place.
fn type_error(line: &str) -> Option<TypeError> {
    let (place, rest) = match line.find("): error TS") {
        Some(at) => (
            line.get(..at),
            line.get(at.saturating_add(3)..).unwrap_or_default(),
        ),
        None => (None, line),
    };
    let rest = rest.strip_prefix("error ")?;
    let (code, message) = rest.split_once(": ")?;
    if !code.starts_with("TS") {
        return None;
    }
    let message = format!("{message} ({code})");
    let Some(place) = place else {
        return Some(TypeError {
            file: None,
            line: None,
            column: None,
            message,
        });
    };
    let (file, at) = place.rsplit_once('(')?;
    let (line_number, column) = at.split_once(',')?;
    Some(TypeError {
        file: Some(file.to_owned()),
        line: line_number.trim().parse().ok(),
        column: column.trim().parse().ok(),
        message,
    })
}

impl ReadErrors {
    fn line(&mut self, line: &str) {
        if let Some(error) = type_error(line) {
            if self.kept.len() < MAX_TYPE_ERRORS {
                self.kept.push(error);
                self.last_kept = true;
            } else {
                self.more = self.more.saturating_add(1);
                self.last_kept = false;
            }
        } else if line.starts_with(' ') {
            if self.last_kept
                && let Some(last) = self.kept.last_mut()
                && last.message.len() < LINE_BYTES
            {
                last.message.push(' ');
                last.message.push_str(line.trim());
            }
        } else if Path::new(line).is_absolute() {
            // A line of the listing.
            if let Some(name) = browser_library(line)
                && self.browser.len() < MAX_BROWSER_FILES
            {
                self.browser.insert(name.to_owned());
            }
        } else if !line.trim().is_empty() {
            self.other.take(line.as_bytes());
            self.other.take(b"\n");
        }
    }
}

impl Sink for TypeErrors {
    fn take(&mut self, bytes: &[u8]) {
        let read = &mut self.read;
        self.lines.feed(bytes, |line| read.line(line));
    }

    fn end(&mut self) {
        let read = &mut self.read;
        self.lines.finish(|line| read.line(line));
    }
}

/// The note `browser-types` when the project's own type check loaded a
/// browser's library files (`browser`, their names; none, no note), in the
/// words for whether the project's SDK has the declarations of the globals.
fn browser_note(browser: &BTreeSet<String>, declarations: Declarations, found: &mut Found) {
    if browser.is_empty() {
        return;
    }
    let files = browser
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let first = format!(
        "tsconfig.json checks the project against a browser's types ({files}), and the code does not run in a browser: what a browser has and the platform does not serve (WebSocket, localStorage, document, window) passes the check and fails in a request."
    );
    let lines = "In tsconfig.json, make \"lib\" [\"ES2022\"] and add \"types\": [\"@vm/sdk/globals\"], then run vibe check again; if this note is still given then, a source file names the library itself in a triple-slash \"reference lib\" line at its top: remove that line";
    let message = match declarations {
        Declarations::InSdk => format!("{first} {lines}"),
        Declarations::NotInSdk => format!(
            "{first} The project's SDK (@vm/sdk) is from before the declarations of what the platform serves, and the SDK this vibe carries has them. {} Then: {lines}",
            super::sdk::UPDATE
        ),
    };
    found.notes.push(
        Notice::note(NoteReason::BrowserTypes, message)
            .with("file", "tsconfig.json")
            .with("declarations", &declarations),
    );
}

/// The `types` check: `tsc --noEmit` with the project's own
/// `tsconfig.json`, and the note `browser-types` when what it loaded holds
/// a browser's library files. `who` names the command in its endings.
async fn types(
    cx: &Cx<'_>,
    packages: &Packages,
    found: &mut Found,
    who: &Who,
) -> Result<(), Ending> {
    // Build information, which `incremental` or `composite` in the
    // project's tsconfig.json would have tsc write beside it, goes to the
    // check's own folder: these two flags are taken whatever the tsconfig
    // says.
    let build_information = cx.own.join("tsc.tsbuildinfo");
    let ran = cx
        .run(
            &[
                packages.tsc.as_os_str(),
                OsStr::new("--noEmit"),
                OsStr::new("-p"),
                OsStr::new("tsconfig.json"),
                OsStr::new("--pretty"),
                OsStr::new("false"),
                OsStr::new("--listFiles"),
                OsStr::new("--incremental"),
                OsStr::new("--tsBuildInfoFile"),
                build_information.as_os_str(),
            ],
            TypeErrors::new(),
            Kept::up_to(TEXT_BYTES),
        )
        .await
        .map_err(|error| tool_failed("node", &format!("cannot be started ({error})"), who))?;
    let errors = ran.out.read;
    browser_note(&errors.browser, packages.declarations, found);
    for error in &errors.kept {
        let message = match (&error.file, error.line, error.column) {
            (Some(file), Some(line), Some(column)) => format!(
                "{file}, line {line}, column {column}: {}. Correct {file} at line {line}, then run vibe check again",
                error.message.trim_end_matches('.')
            ),
            _ => format!(
                "{}. The compiler gives this with no place in a file: correct what it names, then run vibe check again",
                error.message.trim_end_matches('.')
            ),
        };
        found.problems.push(
            Notice::new("type-error", message)
                .found_by("types")
                .with("file", &error.file)
                .with("line", &error.line)
                .with("column", &error.column),
        );
    }
    if errors.more > 0 {
        let more = errors.more;
        let s = if more == 1 { "" } else { "s" };
        found.problems.push(
            Notice::new(
                "type-error",
                format!("and {more} more type error{s} after these {MAX_TYPE_ERRORS}: correct these first, then run vibe check again to see the rest"),
            )
            .found_by("types")
            .with("more", &more),
        );
    }
    if errors.kept.is_empty() && !ran.status.success() {
        found.problems.push(
            Notice::new(
                "type-error",
                format!(
                    "tsc {} and gave no error it could place ({}): correct what it names, then run vibe check again",
                    ended(ran.status),
                    cx.words(&ran.err.text(), &errors.other.text())
                ),
            )
            .found_by("types")
            .with("file", &None::<String>)
            .with("line", &None::<u64>)
            .with("column", &None::<u64>),
        );
    }
    Ok(())
}

#[cfg(test)]
mod report_tests {
    use serde_json::json;

    use super::{Found, report};

    fn shown(done: &super::Done) -> serde_json::Value {
        serde_json::to_value(&done.json).expect("a report is written")
    }

    #[test]
    fn a_check_with_no_problem_is_ok_and_has_no_error() {
        let found = Found {
            problems: vec![],
            warnings: vec![super::Notice::new("w", "careful")],
            notes: vec![],
        };
        let done = report(found, "").map_err(|e| e.reason).expect("it passed");
        assert_eq!(
            shown(&done),
            json!({"ok": true, "problems": [],
                "warnings": [{"reason": "w", "message": "careful"}], "notes": []})
        );
    }

    #[test]
    fn a_check_with_problems_ends_with_the_error_beside_the_report() {
        let found = Found {
            problems: vec![super::Notice {
                check: Some("types".into()),
                ..super::Notice::new("type-error", "bad")
            }],
            warnings: vec![],
            notes: vec![],
        };
        let ending = report(found, "").err().expect("it failed");
        assert_eq!(ending.reason, "check-failed");
        let (_, done) = ending.printed();
        let wire = shown(&done);
        assert_eq!(wire["ok"], json!(false));
        assert_eq!(wire["problems"][0]["reason"], json!("type-error"));
        assert_eq!(wire["error"]["reason"], json!("check-failed"));
        assert_eq!(
            wire["error"]["message"],
            json!("the check found 1 problem; the first: bad")
        );
    }
}

#[cfg(test)]
mod registry_tests {
    use std::net::SocketAddr;

    use serde_json::json;

    use super::super::client::{Installation, Route};
    use super::super::shaped;
    use super::Registry;

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    #[test]
    fn the_registry_tells_a_resources_kind_and_the_builders_access() {
        let registry: Registry = shaped(
            at(),
            json!({"resources": [
                {"name": "orders", "kind": "postgres", "description": "", "owner": "o",
                    "contact": "c", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z",
                    "your_access": "write"},
                {"name": "files", "kind": "storage", "description": "", "owner": "o",
                    "contact": "c", "created_by": "u0", "created_at": "2026-01-01T00:00:00.000000Z",
                    "your_access": null}]}),
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(
            registry.kind_of("orders"),
            Some(crate::resources::ResourceKind::Postgres)
        );
        assert_eq!(
            registry.kind_of("files"),
            Some(crate::resources::ResourceKind::Storage)
        );
        assert_eq!(registry.kind_of("none"), None);
        assert_eq!(registry.access_of("orders"), Some(Some("write")));
        assert_eq!(registry.access_of("files"), Some(None));
        assert_eq!(registry.access_of("none"), None);
    }

    #[test]
    fn what_is_not_a_registry_is_unexpected() {
        for wire in [
            json!({}),
            json!([]),
            json!(null),
            json!({"resources": [{}]}),
        ] {
            let ending = shaped::<Registry>(at(), wire)
                .err()
                .unwrap_or_else(|| unreachable!());
            assert_eq!(
                (ending.reason.as_str(), ending.code),
                ("unexpected-answer", 1)
            );
        }
    }
}
