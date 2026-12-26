//! A checkout is a local Git repository with no remote. The signed-in
//! HTTP client alone handles the credential and the destination.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use hyper::{Method, StatusCode};
use tokio::process::Command;

use super::credential_file::Kept;
use super::project_tools::{Bounded, Scratch, Signals, Who, own_folder_failed};
use super::theirs::Theirs;
use super::{
    Done, Ending, Exit, Output, client, get_signed_in, not_success, shaped, unwritten, versions,
};
use crate::api::wire::{Checkout, Published, Pushes, Upload};
use crate::api_path::{ApiPath, shape::SourceQuery};
use crate::hosted_git::{self as git, Problem, command, run};
use crate::registry::ApplicationName;
use serde::Serialize;

const WHO: Who = Who {
    command: "vibe push",
    the: "the push",
    folder: "vibe-push",
};

#[derive(clap::Args)]
pub struct CloneArgs {
    #[arg(value_parser = super::admin::any_application_name)]
    application: ApplicationName,
    directory: PathBuf,
    /// Retrieve a previous pushed commit by its full SHA-1.
    #[arg(long)]
    commit: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

#[derive(clap::Args)]
pub struct PushesArgs {
    #[arg(value_parser = super::admin::any_application_name)]
    application: ApplicationName,
    #[command(flatten)]
    pub output: Output,
}

#[derive(clap::Args)]
pub struct PushArgs {
    #[arg(value_parser = super::admin::any_application_name)]
    application: ApplicationName,
    #[arg(long)]
    project: Option<PathBuf>,
    #[command(flatten)]
    consent: Consent,
    #[command(flatten)]
    pub output: Output,
}

#[derive(clap::Args)]
pub(super) struct Consent {
    /// Only after asking the Builder to approve this upload of the whole
    /// repository history, including deleted files, to the named destination.
    #[arg(long)]
    allow_source_upload: bool,
    /// Required with --allow-source-upload. Use the confirmation from vibe source-target only after Builder approval.
    #[arg(long)]
    confirm_source: Option<String>,
}

#[derive(clap::Args)]
pub struct TargetArgs {
    #[arg(long)]
    project: Option<PathBuf>,
    /// Preview a push from a plain Git repository without reading a Manifest.
    #[arg(long,value_parser=super::admin::any_application_name)]
    application: Option<ApplicationName>,
    #[command(flatten)]
    pub output: Output,
}

pub(super) fn unavailable() -> Ending {
    Ending::new(
        Exit::Failed,
        "source-unavailable",
        "Ask the installer to upgrade the installation to support Git source uploads before deploying or pushing.".to_owned(),
    )
}

#[derive(Serialize)]
struct Preview<'a> {
    application: &'a ApplicationName,
    application_id: Option<i64>,
    git_commit: &'a str,
    confirmation: String,
    message: String,
}

impl Target {
    fn preview<'a>(
        &self,
        kept: &Kept,
        installation: &str,
        application: &'a ApplicationName,
        git_commit: &'a str,
    ) -> Preview<'a> {
        const CREATE_ONLY: &str = "create-";
        let domain = &kept.domain;
        let actor = kept.user.for_json();
        let hosted = |destination: &str| {
            crate::hex::sha256(format!("hosted-v2\0{installation}\0{domain}\0{application}\0{actor}\0{git_commit}\0{destination}").as_bytes())
        };
        let (confirmation, scope) = match (&self.destination, self.id) {
            (Some(destination), _) => (
                destination.confirmation(installation, domain, application, git_commit),
                format!(
                    "Application id {}, external Git {} (generation {}). The external Git host controls who can read it.",
                    destination.application_id,
                    Theirs::from(destination.repository.as_str()),
                    Theirs::from(destination.generation.as_str()),
                ),
            ),
            (None, Some(id)) => {
                let url = crate::api::wire::git_url(domain, application, id);
                (hosted(&url), format!("Application id {id}, hosted Git {url}. All Contributors can read it."))
            }
            (None, None) => (
                format!("{CREATE_ONLY}{}", hosted(CREATE_ONLY)),
                "creation only: create this Application and upload to its new hosted Git repository. All Contributors can read it.".to_owned(),
            ),
        };
        let message = format!(
            "Ask the Builder before uploading the whole repository history reachable from commit {git_commit}, including deleted files and every file of the project directory. Installation {domain} ({installation}), User {}, Application {application}, {scope}",
            kept.user
        );
        Preview {
            application,
            application_id: self.id,
            git_commit,
            confirmation,
            message,
        }
    }
}

impl Consent {
    fn require(&self, preview: Preview<'_>) -> Result<(), Ending> {
        let Preview {
            confirmation,
            message,
            ..
        } = preview;
        if self.allow_source_upload && self.confirm_source.as_ref() == Some(&confirmation) {
            return Ok(());
        }
        let retry = format!(
            "Only with explicit approval for this invocation retry with --allow-source-upload --confirm-source {confirmation}."
        );
        Err(Ending::new(
            Exit::Refused,
            "source-upload-confirmation-required",
            message,
        )
        .amended(&retry, "confirmation", &confirmation))
    }
}

/// Resolve an existing directory through its canonical path, with async
/// filesystem calls. A caller's project folder and Git's reported
/// working-tree root are both checked this way.
async fn canonical_directory(path: &Path) -> Option<PathBuf> {
    let folder = tokio::fs::canonicalize(path).await.ok()?;
    match tokio::fs::metadata(&folder).await {
        Ok(meta) if meta.is_dir() => Some(folder),
        _ => None,
    }
}

/// A push only needs a working tree. Resolve it as an existing directory;
/// [`Repository::open`] then asks Git for the reported working-tree root.
async fn working_tree(path: Option<&Path>) -> Result<PathBuf, Ending> {
    let folder = path.unwrap_or_else(|| Path::new("."));
    canonical_directory(folder).await.ok_or_else(no_commit)
}

pub(super) async fn preview(args: &TargetArgs) -> Result<Done, Ending> {
    let who = Who {
        command: "vibe source-target",
        the: "the preview",
        folder: "vibe-source-target",
    };
    let signed = super::check::signed_in().await?;
    let installation = signed.source_installation.ok_or_else(unavailable)?;
    let kept = &signed.kept;
    let project = match &args.application {
        Some(_) => None,
        None => Some(super::check::project(args.project.as_deref(), &who)?),
    };
    bounded(&who, async {
        let project = match project {
            Some(project) => project,
            None => working_tree(args.project.as_deref()).await?,
        };
        let own = Scratch::make(&who).map_err(|e| own_folder_failed(&e, &who))?;
        let repo = Repository::open(&project, &own.path).await?;
        let name;
        let application = if let Some(application) = &args.application {
            application
        } else {
            use super::{check, project_tools::Cx};
            let cx = Cx::new(&project, &own.path, &who);
            let stage = std::cell::Cell::new(check::Stage::SignIn);
            let checks = check::Checks::begin(&cx, &who, &stage, &signed.registry).await?;
            let manifest = checks.manifest().ok_or_else(|| {
                Ending::new(
                    Exit::Failed,
                    "invalid-manifest",
                    "Check manifest.ts or specify --application for a plain Git repository."
                        .to_owned(),
                )
            })?;
            name = super::deploy::manifest_name(manifest)?;
            &name
        };
        let target = if args.application.is_some() {
            expected(kept, application, None).await?
        } else {
            match super::deploy::lookup(kept, application).await? {
                None => Target::default(),
                Some(found) => expected(kept, application, found.application_id).await?,
            }
        };
        let preview = target.preview(kept, &installation, application, &repo.tip);
        let text = format!(
            "{}\nConfirmation: {}\n",
            preview.message, preview.confirmation
        );
        Ok(Done::of(&preview, text)?)
    })
    .await
}

fn failed(_: Problem) -> Ending {
    Ending::new(Exit::Failed, "git-failed",
        "Git could not read or verify this history. Use a complete SHA-1 repository and a pack up to 5 MiB with at most 50,000 objects and 64 MiB expanded.".to_owned())
}

/// Only rev-parse reads the project's own repository metadata. Status,
/// committed file reads and packing run against a fresh private Git
/// directory, without its hooks, filters, grafts, replace refs or remotes.
pub(super) struct Repository {
    root: PathBuf,
    metadata: PathBuf,
    index: PathBuf,
    objects: PathBuf,
    pub tip: String,
}

async fn require_git(own: &Path) -> Result<(), Ending> {
    // A failed exec of prlimit is a spawn error. A missing Git inside
    // prlimit instead makes the wrapper exit unsuccessfully.
    match run(command(own).arg("--version"), None, 1024).await {
        Ok(_) => Ok(()),
        #[cfg(target_os = "linux")]
        Err(Problem::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(Ending::new(
                Exit::Failed,
                "prlimit-missing",
                "Install /usr/bin/prlimit (util-linux) to run Git with resource limits.".to_owned(),
            ))
        }
        Err(Problem::Invalid) if git::probe(own).await.is_ok() => Err(Ending::new(
            Exit::Failed,
            "git-too-old",
            "Install Git 2.45 or later with support for --no-lazy-fetch.".to_owned(),
        )),
        Err(Problem::Invalid | Problem::Io(_)) => Err(Ending::new(
            Exit::Failed,
            "git-missing",
            "Install git and put it on the PATH, then try again.".to_owned(),
        )),
        Err(problem) => Err(failed(problem)),
    }
}

impl Repository {
    pub(super) async fn open(project: &Path, own: &Path) -> Result<Self, Ending> {
        require_git(own).await?;
        // Ask Git itself to discover the repository and its working-tree
        // root. A stale .git marker is not an independent repository, and
        // core.worktree can make Git report another directory.
        let output = run(
            command(project).args([
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-path",
                "index",
                "--git-path",
                "objects",
                "--verify",
                "--quiet",
                "HEAD",
            ]),
            None,
            16 * 1024,
        )
        .await
        .map_err(|_| no_commit())?;
        let text = std::str::from_utf8(&output).map_err(|_| no_commit())?;
        let mut lines = text.lines();
        let root = PathBuf::from(lines.next().ok_or_else(no_commit)?);
        let index = PathBuf::from(lines.next().ok_or_else(no_commit)?);
        let objects = PathBuf::from(lines.next().ok_or_else(no_commit)?);
        let tip = lines
            .next()
            .filter(|s| git::commit(s))
            .ok_or_else(no_commit)?
            .to_owned();
        if lines.next().is_some()
            || !root.is_absolute()
            || !index.is_absolute()
            || !objects.is_absolute()
        {
            return Err(no_commit());
        }
        // A work-tree root Git reports must resolve to a directory; a
        // missing core.worktree fails closed instead of looking nested.
        let root = canonical_directory(&root).await.ok_or_else(no_commit)?;
        if root != project {
            return Err(nested_project());
        }
        let metadata = own.join("read-git");
        crate::disk::create_private_folder(&metadata).map_err(|e| own_folder_failed(&e, &WHO))?;
        run(
            command(&metadata).args([
                "init",
                "-q",
                "--template=",
                "--initial-branch=main",
                "--object-format=sha1",
            ]),
            None,
            0,
        )
        .await
        .map_err(failed)?;
        let repo = Self {
            root,
            metadata: metadata.join(".git"),
            index,
            objects,
            tip,
        };
        run(
            repo.command(project)
                .args(["update-ref", "--no-deref", "HEAD", &repo.tip]),
            None,
            0,
        )
        .await
        .map_err(failed)?;
        Ok(repo)
    }

    pub(super) fn command(&self, project: &Path) -> Command {
        let mut cmd = command(project);
        cmd.env("GIT_DIR", &self.metadata)
            .env("GIT_WORK_TREE", &self.root)
            .env("GIT_INDEX_FILE", &self.index)
            .env("GIT_OBJECT_DIRECTORY", &self.objects);
        cmd
    }

    pub(super) async fn upload(
        self,
        kept: &Kept,
        application: &ApplicationName,
        installation: &str,
        target: &Target,
        consent: &Consent,
    ) -> Result<Packed, Ending> {
        consent.require(target.preview(kept, installation, application, &self.tip))?;
        let input = format!("{}\n", self.tip);
        let pack = run(
            self.command(&self.root).args([
                "pack-objects",
                "--stdout",
                "--revs",
                "--no-reuse-object",
                "--no-reuse-delta",
                "--no-use-bitmap-index",
                "--window=0",
            ]),
            Some(Bytes::from(input)),
            git::PACK_BYTES,
        )
        .await
        .map_err(failed)?;
        // Recheck reachability in isolation before sending a byte.
        let verify = self.metadata.with_file_name("verify");
        crate::disk::create_private_folder(&verify).map_err(|e| own_folder_failed(&e, &WHO))?;
        let pack = Bytes::from(pack);
        git::import(&verify, &self.tip, Bytes::clone(&pack))
            .await
            .map_err(failed)?;
        Ok(Packed {
            confirmation: target
                .destination
                .as_ref()
                .and(consent.confirm_source.clone()),
            git_commit: self.tip,
            pack: STANDARD.encode(pack),
            request_id: crate::random::hex::<16>().map_err(|_| failed(Problem::Busy))?,
        })
    }
}

fn no_commit() -> Ending {
    Ending::new(Exit::Failed,"not-a-repository","Use a Git repository with a committed HEAD (40 hex digits). Commit your work and try again.".to_owned())
}

fn nested_project() -> Ending {
    Ending::new(
        Exit::Failed,
        "nested-project",
        "The project is not the working-tree root Git reports: it is inside a larger Git repository or its repository reports another working-tree root. Separate it into its own repository rooted at the project directory (git init, then commit), then try again. Nothing was built or sent.".to_owned(),
    )
}

pub(super) struct Packed {
    git_commit: String,
    pack: String,
    confirmation: Option<String>,
    request_id: String,
}

impl Packed {
    pub(super) fn bind(self, application_id: i64, target: &Target) -> Upload {
        Upload {
            application_id,
            expected: target.expected.clone(),
            confirmation: self.confirmation,
            git_commit: self.git_commit,
            pack: self.pack,
            request_id: self.request_id,
        }
    }
}

/// Kept outside the cancellable operation so interruption and timeout get
/// the same guidance as a dropped connection. An external ref can remain
/// even after the installation answers or a later deployment step fails.
pub(super) enum Recovery {
    None,
    HostedSource,
    HostedVersion,
    External(String),
}

impl Recovery {
    pub(super) fn warning(self, ending: Ending, application: &ApplicationName) -> Ending {
        let missing = match self {
            Self::None => return ending,
            Self::External(commit) => return external_warning(ending, application, &commit),
            Self::HostedSource => "The hosted Git push may have been recorded.",
            Self::HostedVersion => "The hosted Git push was recorded.",
        };
        ending.with_sentence(
            &format!("{missing} Check vibe pushes {application} and vibe versions {application} before asking the Builder to approve a retry. Another invocation may add a push audit entry."),
            None,
        )
    }
}

pub(super) async fn publish(
    kept: &Kept,
    application: &ApplicationName,
    upload: &Upload,
    recovery: &mut Recovery,
) -> Result<Published, Ending> {
    let bytes = serde_json::to_vec(upload).map_err(unwritten)?;
    let response = client::observed(
        &kept.at(),
        Method::POST,
        &ApiPath::Source(application).target(),
        client::Sign::Credential(&kept.credential),
        Some(Bytes::from(bytes)),
        client::ANSWER_TIMEOUT,
        || {
            *recovery = match upload.confirmation {
                Some(_) => Recovery::External(upload.git_commit.clone()),
                None => Recovery::HostedSource,
            };
        },
    )
    .await
    .map_err(|error| super::failed(kept.at(), error))?;
    // A 403 can come from either Contributor check. Only the installation
    // knows whether receive-pack was sent between them. If the response
    // lost this header, keep the warning for an uncertain external write.
    let update = response
        .headers
        .get(crate::api::wire::EXTERNAL_REF_UPDATE)
        .and_then(|value| value.to_str().ok())
        .and_then(git::external::RefUpdate::of);
    let refused = match recovery {
        Recovery::External(_) => {
            !response.reply.status.is_success() && update == Some(git::external::RefUpdate::NotSent)
        }
        Recovery::HostedSource => response.reply.status.is_client_error(),
        _ => false,
    };
    if refused {
        *recovery = Recovery::None;
    }
    let json = super::accepted_reply(kept, response.reply, &[StatusCode::CREATED])?
        .map_err(|reply| not_success(kept.at(), &reply))?;
    let published: Published = shaped(kept.at(), json)?;
    if &published.application != application
        || published.git_commit != upload.git_commit
        || published.application_id != upload.application_id
        || !git::publication_id(&published.receipt)
        || published.receipt == upload.request_id
    {
        return Err(failed(Problem::Invalid));
    }
    if matches!(recovery, Recovery::HostedSource) {
        *recovery = Recovery::None;
    }
    Ok(published)
}

#[derive(Default)]
pub(super) struct Target {
    pub id: Option<i64>,
    expected: Option<String>,
    pub destination: Option<crate::hosted_git::external::Destination>,
}

pub(super) async fn expected(
    kept: &Kept,
    application: &ApplicationName,
    first: Option<i64>,
) -> Result<Target, Ending> {
    let history: Pushes = shaped(
        kept.at(),
        get_signed_in(kept, &ApiPath::Pushes(application).target()).await?,
    )?;
    if &history.application != application
        || history.application_id <= 0
        || first.is_some_and(|id| id != history.application_id)
        || history.git_url
            != crate::api::wire::git_url(&kept.domain, application, history.application_id)
    {
        return Err(failed(Problem::Invalid));
    }
    use crate::hosted_git::external::Publication;
    let destination =
        match history.destination {
            None => None,
            Some(Publication::External(destination)) => {
                if destination.application_id != history.application_id
                    || destination.actor != kept.user.for_json()
                {
                    return Err(failed(Problem::Invalid));
                }
                Some(destination)
            }
            Some(Publication::Disabled) => return Err(Ending::new(
                Exit::Refused,
                "source-unavailable",
                "External Git publication is disabled. Ask the installer to restore the binding."
                    .to_owned(),
            )),
        };
    Ok(Target {
        id: Some(history.application_id),
        destination,
        expected: history.pushes.into_iter().next().map(|row| row.git_commit),
    })
}

pub(super) async fn push(args: &PushArgs) -> Result<Done, Ending> {
    let signed = super::check::signed_in().await?;
    let installation = signed.source_installation.ok_or_else(unavailable)?;
    let kept = signed.kept;
    let application = &args.application;
    // Check expiry and standing before reading local history. Publication
    // checks both again; this preflight never authorizes a later write.
    let expected = expected(&kept, application, None).await?;
    let id = expected.id.ok_or_else(unavailable)?;

    let mut recovery = Recovery::None;
    bounded(&WHO, async {
        let project = working_tree(args.project.as_deref()).await?;
        let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
        let repo = Repository::open(&project, &own.path).await?;
        let upload = repo
            .upload(&kept, application, &installation, &expected, &args.consent)
            .await?
            .bind(id, &expected);
        let published = publish(&kept, application, &upload, &mut recovery).await?;
        Ok(Done::of(
            &published,
            format!("Pushed {} to {application}.\n", published.git_commit),
        )?)
    })
    .await
    .map_err(|ending| recovery.warning(ending, application))
}

fn external_warning(ending: Ending, application: &ApplicationName, commit: &str) -> Ending {
    let reference = git::external::reference(commit);
    ending.amended(
        &format!("The external Git remote may have changed. A failed deploy cannot undo the push. Check {reference}, vibe pushes {application} and vibe versions {application} before retrying with the Builder's approval. A new invocation may record another push."),
        "external_push_may_remain",
        &true,
    )
}

async fn bounded(
    who: &Who,
    operation: impl Future<Output = Result<Done, Ending>>,
) -> Result<Done, Ending> {
    match Signals::listen(who)?
        .within(Duration::from_secs(90), operation)
        .await
    {
        Bounded::Ended(result) => result,
        Bounded::Interrupted(_) => Err(Ending::new(
            Exit::Failed,
            "interrupted",
            format!("{} was interrupted.", who.command),
        )),
        Bounded::TimedOut => Err(failed(Problem::Busy)),
    }
}

#[derive(Serialize)]
struct Cloned {
    application: ApplicationName,
    git_commit: String,
}

pub(super) async fn checkout(args: &CloneArgs) -> Result<Done, Ending> {
    let kept = versions::signed_in_for(&args.application)?;
    let application = &args.application;
    let query = SourceQuery {
        commit: args.commit.as_deref(),
    };
    let path = ApiPath::Source(application)
        .with_query(&query)
        .map_err(unwritten)?;
    let checkout: Checkout = shaped(kept.at(), get_signed_in(&kept, &path).await?)?;
    if args
        .commit
        .as_ref()
        .is_some_and(|tip| tip != &checkout.git_commit)
    {
        return Err(failed(Problem::Invalid));
    }
    let pack = STANDARD
        .decode(checkout.pack)
        .map_err(|_| failed(Problem::Invalid))?;
    let cannot_create = |_| {
        Ending::new(
            Exit::Failed,
            "clone-directory",
            "Choose a new directory under an existing writable folder.".to_owned(),
        )
    };
    let who = Who {
        command: "vibe clone",
        the: "the clone",
        folder: "vibe-clone",
    };
    bounded(&who, async {
        let parent = args.directory.parent().unwrap_or_else(|| Path::new("."));
        let staging = Scratch::under(&who, parent).map_err(cannot_create)?;
        require_git(&staging.path).await?;
        let dir = staging.path.join("checkout");
        crate::disk::create_private_folder(&dir).map_err(cannot_create)?;
        git::import(&dir, &checkout.git_commit, Bytes::from(pack))
            .await
            .map_err(failed)?;
        run(
            command(&dir).args(["reset", "--hard", "-q", "HEAD"]),
            None,
            0,
        )
        .await
        .map_err(failed)?;
        crate::disk::publish_folder(&dir, &args.directory).map_err(cannot_create)?;
        let text = format!("Cloned {application} at {}.\n", checkout.git_commit);
        Ok(Done::of(
            &Cloned {
                application: application.clone(),
                git_commit: checkout.git_commit,
            },
            text,
        )?)
    })
    .await
}

pub(super) async fn pushes(args: &PushesArgs) -> Result<Done, Ending> {
    let kept = versions::signed_in_for(&args.application)?;
    let history: Pushes = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Pushes(&args.application).target()).await?,
    )?;
    let mut text = format!(
        "Git: {}\nPushes to {} (newest first):\n",
        Theirs::from(history.git_url.as_str()),
        history.application
    );
    for push in &history.pushes {
        writeln!(
            text,
            "{}  {}  {}",
            push.pushed_at.text(),
            Theirs::from(push.git_commit.as_str()),
            Theirs::from(push.pushed_by.as_str())
        )
        .ok();
    }
    Ok(Done::of(&history, text)?)
}
