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
    /// External Git only: the confirmation returned for this repository and commit.
    #[arg(long)]
    confirm_source: Option<String>,
}

impl Consent {
    fn require(
        &self,
        kept: &Kept,
        application: &ApplicationName,
        tip: &str,
        target: &Target,
    ) -> Result<(), Ending> {
        if let Some(destination) = &target.destination {
            let confirmation = destination.confirmation(tip);
            if self.allow_source_upload && self.confirm_source.as_ref() == Some(&confirmation) {
                return Ok(());
            }
            let message = format!(
                "Ask the Builder before uploading commit {tip} of {application} and its entire reachable history, including deleted files and other projects, to {}. The external Git host controls who can read it.",
                Theirs::from(destination.repository.as_str())
            );
            let retry = format!(
                "Only with explicit approval retry with --allow-source-upload --confirm-source {confirmation}."
            );
            return Err(Ending::new(
                Exit::Refused,
                "source-upload-confirmation-required",
                message,
            )
            .amended(&retry, "confirmation", &confirmation));
        }
        if self.allow_source_upload && self.confirm_source.is_none() {
            return Ok(());
        }
        Err(Ending::new(
            Exit::Refused,
            "source-upload-confirmation-required",
            format!(
                "Ask the Builder before uploading the whole repository history reachable from the selected commit, including deleted files and files outside the project directory, to {application} on {}. All Contributors can read this source. Only with explicit approval for this upload, repeat the command with --allow-source-upload.",
                Theirs::from(kept.at().options())
            ),
        ))
    }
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
        let root = project
            .ancestors()
            .find(|p| p.join(".git").exists())
            .ok_or_else(no_commit)?;
        let output = run(
            command(root).args([
                "rev-parse",
                "--path-format=absolute",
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
        let index = PathBuf::from(lines.next().ok_or_else(no_commit)?);
        let objects = PathBuf::from(lines.next().ok_or_else(no_commit)?);
        let tip = lines
            .next()
            .filter(|s| git::commit(s))
            .ok_or_else(no_commit)?
            .to_owned();
        if lines.next().is_some() || !index.is_absolute() || !objects.is_absolute() {
            return Err(no_commit());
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
            root: root.to_path_buf(),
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
        target: &Target,
        consent: &Consent,
    ) -> Result<Upload, Ending> {
        consent.require(kept, application, &self.tip, target)?;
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
        Ok(Upload {
            expected: target.expected.clone(),
            confirmation: consent.confirm_source.clone(),
            git_commit: self.tip,
            pack: STANDARD.encode(pack),
            receipt: crate::random::hex::<16>().map_err(|_| failed(Problem::Busy))?,
        })
    }
}

fn no_commit() -> Ending {
    Ending::new(Exit::Failed,"not-a-repository","Use a Git repository with a committed HEAD (40 hex digits). Commit your work and try again.".to_owned())
}

pub(super) async fn publish(
    kept: &Kept,
    application: &ApplicationName,
    upload: &Upload,
    sending: impl FnOnce(),
) -> Result<Published, Ending> {
    let bytes = serde_json::to_vec(upload).map_err(unwritten)?;
    let response = client::observed(
        &kept.at(),
        Method::POST,
        &ApiPath::Source(application).target(),
        client::Sign::Credential(&kept.credential),
        Some(Bytes::from(bytes)),
        client::ANSWER_TIMEOUT,
        sending,
    )
    .await
    .map_err(|error| super::failed(kept.at(), error))?;
    let json = super::accepted_reply(kept, response.reply, &[StatusCode::CREATED])?
        .map_err(|reply| not_success(kept.at(), &reply))?;
    let published: Published = shaped(kept.at(), json)?;
    if &published.application != application || published.git_commit != upload.git_commit {
        return Err(failed(Problem::Invalid));
    }
    Ok(published)
}

#[derive(Default)]
pub(super) struct Target {
    expected: Option<String>,
    pub destination: Option<crate::hosted_git::external::Destination>,
}

pub(super) async fn expected(kept: &Kept, application: &ApplicationName) -> Result<Target, Ending> {
    let history: Pushes = shaped(
        kept.at(),
        get_signed_in(kept, &ApiPath::Pushes(application).target()).await?,
    )?;
    if &history.application != application {
        return Err(failed(Problem::Invalid));
    }
    use crate::hosted_git::external::Publication;
    let destination =
        match history.destination {
            None => None,
            Some(Publication::External(destination)) => Some(destination),
            Some(Publication::Disabled) => return Err(Ending::new(
                Exit::Refused,
                "source-unavailable",
                "External Git publication is disabled. Ask the installer to restore the binding."
                    .to_owned(),
            )),
        };
    Ok(Target {
        destination,
        expected: history.pushes.into_iter().next().map(|row| row.git_commit),
    })
}

pub(super) async fn push(args: &PushArgs) -> Result<Done, Ending> {
    let kept = versions::signed_in_for(&args.application)?;
    let application = &args.application;
    // Check expiry and standing before reading local history. Publication
    // checks both again; this preflight never authorizes a later write.
    let expected = expected(&kept, application).await?;

    let project = super::check::project(args.project.as_deref(), &WHO)?;
    let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
    let mut external_commit = None;
    bounded(&WHO, async {
        let repo = Repository::open(&project, &own.path).await?;
        let upload = repo
            .upload(&kept, application, &expected, &args.consent)
            .await?;
        let published = publish(&kept, application, &upload, || {
            if expected.destination.is_some() {
                external_commit = Some(upload.git_commit.clone());
            }
        }).await?;
        Ok(Done::of(
            &published,
            format!("Pushed {} to {application}.\n", published.git_commit),
        )?)
    })
    .await
    .map_err(|ending| match external_commit {
        Some(commit) => ending.amended(
            &format!("The external Git remote may have changed. Check {} before retrying with the Builder's approval.", git::external::reference(&commit)),
            "external_push_may_remain",
            &true,
        ),
        None => ending,
    })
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
            &Published {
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
    let mut text = format!("Pushes to {} (newest first):\n", history.application);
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
