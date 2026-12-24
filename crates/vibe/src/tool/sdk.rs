//! `vibe sdk update`: put the SDK of `vibe new` in an existing project.
//! npm owns both the dependency edit and the lock. Even when it exits
//! successfully, check what it saved and what it actually installed.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::child::{self, Kept};
use super::project_tools::{
    Bounded, DEFAULT_TIMEOUT, Scratch, Signals, Who, ended, own_folder_failed, package,
};
use super::template::{SDK, SDK_TARBALL, WORKSPACE_SDK, tarball_path};
use super::{Done, Ending, Exit, Output, file_problem, no_link, project_of, write_whole};

const WHO: Who = Who {
    command: "vibe sdk update",
    the: "the SDK update",
    folder: "vibe-sdk-update",
};
pub(super) const UPDATE: &str =
    "Run vibe sdk update to put this tool's SDK in .vibe/packages/ and install it.";
const RELEASE_NOTES: &str = "https://github.com/Irvingouj/vm-manager/releases";

#[derive(clap::Args)]
pub struct SdkArgs {
    #[command(subcommand)]
    pub command: SdkCommand,
}

#[derive(clap::Subcommand)]
pub enum SdkCommand {
    /// Install the SDK bundled with this tool using npm, without running lifecycle scripts.
    Update(UpdateArgs),
}

#[derive(clap::Args)]
pub struct UpdateArgs {
    /// The project to update; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the update may take, in seconds (1 to 3600; 300 without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), Duration::from_secs))]
    pub timeout: Option<Duration>,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Deserialize)]
struct Project {
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Installed {
    #[serde(rename = "name")]
    package: String,
    version: String,
}

fn installed_version(dir: &Path) -> Option<String> {
    let sdk: Installed = package(dir)?;
    (sdk.package == "@vm/sdk").then_some(sdk.version)
}

/// Resolve workspace installs as for check, without requiring any tooling files.
pub(super) fn project_version(project: &Path) -> Option<String> {
    let project = project.canonicalize().ok()?;
    let dir = super::project_tools::package_dir(&project, "@vm/sdk")?;
    installed_version(&dir)
}

pub(super) fn version_warning(version: &str) -> Option<String> {
    match version {
        SDK | WORKSPACE_SDK => None,
        _ => Some(format!(
            "The project's @vm/sdk ({version}) differs from the SDK this vibe carries ({SDK}). {UPDATE}"
        )),
    }
}

/// Check the major before starting any code from the project's SDK. Hashes
/// distinguish builds but have no ordering.
pub(super) fn compatible_version(dir: &Path) -> Result<String, Ending> {
    let version = installed_version(dir).ok_or_else(|| {
        Ending::new(
            Exit::Failed,
            "not-installed",
            format!("The installed @vm/sdk has no readable package name and version. {UPDATE}"),
        )
    })?;
    if version.split('.').next() != WORKSPACE_SDK.split('.').next() {
        return Err(Ending::theirs(
            Exit::Failed,
            "sdk-incompatible",
            &format!(
                "The project's @vm/sdk ({version}) has a different major version from this tool's SDK ({WORKSPACE_SDK}). {UPDATE}"
            ),
        ));
    }
    Ok(version)
}

#[derive(Serialize)]
struct Updated {
    ok: bool,
    version: &'static str,
    release_notes: &'static str,
}

pub(super) async fn update(args: &UpdateArgs) -> Result<Done, Ending> {
    let project = project_of(args.project.as_deref(), WHO.command)?;
    let mut signals = Signals::listen(&WHO)?;
    let own = Scratch::make(&WHO).map_err(|e| own_folder_failed(&e, &WHO))?;
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    match signals.within(limit, install(&project, &own.path)).await {
        Bounded::Ended(result) => result?,
        Bounded::TimedOut => {
            return Err(Ending::new(
                Exit::Failed,
                "sdk-update-timed-out",
                format!(
                    "The SDK update was stopped after {} s. Run vibe sdk update again with a larger --timeout in seconds",
                    limit.as_secs()
                ),
            ));
        }
        Bounded::Interrupted(signal) => {
            return Err(Ending::new(
                Exit::Failed,
                "interrupted",
                format!("The SDK update was interrupted ({signal}). Run vibe sdk update again"),
            ));
        }
    }
    Ok(Done::of(
        &Updated {
            ok: true,
            version: SDK,
            release_notes: RELEASE_NOTES,
        },
        format!("Installed @vm/sdk {SDK}.\nRelease notes: {RELEASE_NOTES}\n"),
    )?)
}

fn npm_failed(what: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "npm-failed",
        format!("npm install {what}. Check your npm setup, then run vibe sdk update again"),
    )
}

async fn install(project: &Path, own: &Path) -> Result<(), Ending> {
    let tarball = tarball_path();
    for path in [
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        ".vibe",
        ".vibe/packages",
        &tarball,
    ] {
        no_link(project, path, WHO.command)?;
    }
    if package::<Project>(project).is_none() {
        return Err(Ending::new(Exit::Failed, "project-file",
            "Cannot read the project's package.json. Check that it is a JSON object with valid dependencies, then run vibe sdk update again".to_owned()));
    }
    fs::create_dir_all(project.join(".vibe/packages"))
        .map_err(|e| file_problem(".vibe/packages", "cannot be made", &e, WHO.command))?;
    write_whole(&project.join(&tarball), SDK_TARBALL, WHO.folder)
        .map_err(|e| file_problem(&tarball, "cannot be written", &e, WHO.command))?;

    let path = format!("./{tarball}");
    let args = [
        "install",
        "--save-prod",
        "--save",
        "--package-lock",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
        "--no-global",
        "--prefix",
        ".",
        &path,
    ];
    // Drain both pipes without printing npm's configuration or credentials.
    let ran = child::run(
        "npm",
        project,
        own,
        &args.map(OsStr::new),
        Kept::up_to(0),
        Kept::up_to(0),
    )
    .await
    .map_err(|e| npm_failed(&format!("could not run ({e}); put npm on the PATH")))?;
    if !ran.status.success() {
        return Err(npm_failed(&ended(ran.status)));
    }
    let expected = format!("file:{tarball}");
    if !package::<Project>(project)
        .is_some_and(|p| p.dependencies.get("@vm/sdk") == Some(&expected))
    {
        return Err(npm_failed("did not save the SDK in package.json"));
    }
    let dir = project.join("node_modules/@vm/sdk");
    if installed_version(&dir).as_deref() != Some(SDK) || !dir.join("tooling/main.js").is_file() {
        return Err(npm_failed(
            "did not install the bundled SDK in node_modules",
        ));
    }
    Ok(())
}
